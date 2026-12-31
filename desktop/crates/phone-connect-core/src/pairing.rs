use std::sync::Arc;
use std::time::Duration;

use rand::RngCore;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::sync::{mpsc, oneshot, Mutex, RwLock};
use tracing::{info, warn};

use crate::config::{now_ms, AppConfig, ConfigStore, TrustedDevice};
use crate::discovery::local_lan_ipv4_addrs;
use crate::error::{CoreError, CoreResult};
use crate::proto::{PairRequest, PairResponse, PairingMethod};
use crate::security::{derive_sas_pin, DeviceIdentity};
use crate::PROTOCOL_VERSION;

pub const DEFAULT_QR_TTL_SECS: u64 = 120;
pub const DEFAULT_PIN_APPROVAL_TIMEOUT_SECS: u64 = 60;

/// JSON payload encoded inside the Desktop pairing QR code.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QrPairingPayload {
    pub version: u32,
    pub device_id: String,
    pub device_name: String,
    pub ips: Vec<String>,
    pub port: u16,
    pub cert_fingerprint_sha256: String,
    pub pairing_token: String,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone)]
struct ActiveQrSession {
    token: String,
    expires_at_ms: u64,
}

/// Emitted to Desktop UI when an unpaired device initiates 6-digit SAS PIN pairing.
#[derive(Debug)]
pub struct PendingPinApproval {
    pub device_id: String,
    pub device_name: String,
    pub cert_fingerprint_sha256: String,
    pub sas_pin: String,
    pub responder: oneshot::Sender<bool>,
}

/// Coordinates QR Code & 6-digit SAS PIN pairing and persists trusted devices.
pub struct PairingManager {
    config: Arc<RwLock<AppConfig>>,
    store: ConfigStore,
    identity: DeviceIdentity,
    active_qr: Mutex<Option<ActiveQrSession>>,
    pin_tx: Option<mpsc::Sender<PendingPinApproval>>,
    pin_timeout: Duration,
}

impl PairingManager {
    pub fn new(
        config: Arc<RwLock<AppConfig>>,
        store: ConfigStore,
        identity: DeviceIdentity,
        pin_tx: Option<mpsc::Sender<PendingPinApproval>>,
    ) -> Self {
        Self {
            config,
            store,
            identity,
            active_qr: Mutex::new(None),
            pin_tx,
            pin_timeout: Duration::from_secs(DEFAULT_PIN_APPROVAL_TIMEOUT_SECS),
        }
    }

    pub fn with_pin_timeout(mut self, timeout: Duration) -> Self {
        self.pin_timeout = timeout;
        self
    }

    pub fn identity(&self) -> &DeviceIdentity {
        &self.identity
    }

    pub fn config(&self) -> &Arc<RwLock<AppConfig>> {
        &self.config
    }

    /// Generates a new single-use QR pairing token valid for `ttl_secs` (default 120s).
    pub async fn start_qr_pairing(&self, ttl_secs: u64, listen_port: u16) -> CoreResult<QrPairingPayload> {
        let mut raw = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        let token = hex::encode(raw);
        let expires_at_ms = now_ms().saturating_add(ttl_secs.saturating_mul(1000));

        {
            let mut guard = self.active_qr.lock().await;
            *guard = Some(ActiveQrSession {
                token: token.clone(),
                expires_at_ms,
            });
        }

        let cfg = self.config.read().await;
        let ips = local_lan_ipv4_addrs()
            .into_iter()
            .map(|ip| ip.to_string())
            .collect();

        Ok(QrPairingPayload {
            version: PROTOCOL_VERSION,
            device_id: cfg.device_id.clone(),
            device_name: cfg.device_name.clone(),
            ips,
            port: listen_port,
            cert_fingerprint_sha256: self.identity.fingerprint_sha256.clone(),
            pairing_token: token,
            expires_at_ms,
        })
    }

    pub async fn cancel_qr_pairing(&self) {
        let mut guard = self.active_qr.lock().await;
        *guard = None;
    }

    pub async fn is_trusted(&self, cert_fingerprint_sha256: &str) -> bool {
        let cfg = self.config.read().await;
        cfg.is_trusted_fingerprint(cert_fingerprint_sha256)
    }

    pub async fn list_trusted(&self) -> Vec<TrustedDevice> {
        self.config.read().await.trusted_devices.clone()
    }

    pub async fn unpair(&self, device_id: &str) -> CoreResult<bool> {
        let mut cfg = self.config.write().await;
        let removed = cfg.remove_trusted_device(device_id);
        if removed {
            self.store.save(&cfg)?;
        }
        Ok(removed)
    }

    /// Processes an incoming `PairRequest` over an authenticated TLS 1.3 connection.
    /// `peer_cert_fp` MUST come from the verified TLS peer certificate, never solely from the payload.
    pub async fn handle_pair_request(
        &self,
        req: PairRequest,
        peer_cert_fp: &str,
        sas_secret: &[u8; 32],
    ) -> CoreResult<PairResponse> {
        let (host_device_id, host_device_name) = {
            let cfg = self.config.read().await;
            (cfg.device_id.clone(), cfg.device_name.clone())
        };

        if req.device_id.trim().is_empty() {
            return Ok(reject(host_device_id, host_device_name, "", "Missing device_id"));
        }

        // If client included its cert fingerprint in the protobuf request, ensure it matches TLS peer cert.
        if !req.cert_fingerprint_sha256.is_empty()
            && !req
                .cert_fingerprint_sha256
                .eq_ignore_ascii_case(peer_cert_fp)
        {
            warn!(
                claimed = %req.cert_fingerprint_sha256,
                actual = %peer_cert_fp,
                "Rejecting pair request with mismatched certificate fingerprint"
            );
            return Ok(reject(
                host_device_id,
                host_device_name,
                "",
                "Client certificate fingerprint mismatch",
            ));
        }

        let method = PairingMethod::try_from(req.method).unwrap_or(PairingMethod::Unspecified);
        match method {
            PairingMethod::QrToken => {
                let valid = {
                    let mut guard = self.active_qr.lock().await;
                    match guard.as_ref() {
                        Some(session) if now_ms() <= session.expires_at_ms => {
                            let matched = bool::from(
                                session.token.as_bytes().ct_eq(req.pairing_token.as_bytes()),
                            );
                            if matched {
                                // Single-use token: consume immediately.
                                *guard = None;
                            }
                            matched
                        }
                        Some(_) => {
                            *guard = None;
                            false
                        }
                        None => false,
                    }
                };

                if !valid {
                    return Ok(reject(
                        host_device_id,
                        host_device_name,
                        "",
                        "Invalid or expired QR pairing token",
                    ));
                }

                self.trust_device(&req.device_id, &req.device_name, peer_cert_fp)
                    .await?;
                info!(device_id = %req.device_id, name = %req.device_name, "Paired device via QR token");

                Ok(PairResponse {
                    accepted: true,
                    reason: String::new(),
                    sas_pin: String::new(),
                    host_device_id,
                    host_device_name,
                })
            }
            PairingMethod::PinSas => {
                let sas_pin =
                    derive_sas_pin(sas_secret, &self.identity.fingerprint_sha256, peer_cert_fp);

                let Some(pin_tx) = &self.pin_tx else {
                    return Ok(reject(
                        host_device_id,
                        host_device_name,
                        &sas_pin,
                        "PIN pairing is not enabled on host",
                    ));
                };

                let (resp_tx, resp_rx) = oneshot::channel();
                let pending = PendingPinApproval {
                    device_id: req.device_id.clone(),
                    device_name: req.device_name.clone(),
                    cert_fingerprint_sha256: peer_cert_fp.to_ascii_lowercase(),
                    sas_pin: sas_pin.clone(),
                    responder: resp_tx,
                };

                if pin_tx.send(pending).await.is_err() {
                    return Err(CoreError::Pairing("PIN approval receiver dropped".into()));
                }

                let approved = match tokio::time::timeout(self.pin_timeout, resp_rx).await {
                    Ok(Ok(true)) => true,
                    Ok(Ok(false)) => {
                        return Ok(reject(
                            host_device_id,
                            host_device_name,
                            &sas_pin,
                            "Pairing rejected by user",
                        ));
                    }
                    Ok(Err(_)) => {
                        return Ok(reject(
                            host_device_id,
                            host_device_name,
                            &sas_pin,
                            "Pairing cancelled by host",
                        ));
                    }
                    Err(_) => {
                        return Ok(reject(
                            host_device_id,
                            host_device_name,
                            &sas_pin,
                            "PIN confirmation timed out",
                        ));
                    }
                };

                if approved {
                    self.trust_device(&req.device_id, &req.device_name, peer_cert_fp)
                        .await?;
                    info!(device_id = %req.device_id, name = %req.device_name, "Paired device via SAS PIN");
                }

                Ok(PairResponse {
                    accepted: true,
                    reason: String::new(),
                    sas_pin,
                    host_device_id,
                    host_device_name,
                })
            }
            PairingMethod::Unspecified => Ok(reject(
                host_device_id,
                host_device_name,
                "",
                "Unsupported pairing method",
            )),
        }
    }

    pub async fn record_last_known_ip(&self, peer_cert_fp: &str, ip: std::net::IpAddr) {
        if ip.is_loopback() || ip.is_unspecified() {
            return;
        }
        let mut cfg = self.config.write().await;
        if cfg.update_trusted_last_ip(peer_cert_fp, &ip.to_string()) {
            let _ = self.store.save(&cfg);
        }
    }

    async fn trust_device(
        &self,
        device_id: &str,
        device_name: &str,
        peer_cert_fp: &str,
    ) -> CoreResult<()> {
        let mut cfg = self.config.write().await;
        let prev_ip = cfg
            .find_trusted_by_fingerprint(peer_cert_fp)
            .and_then(|d| d.last_known_ip.clone());
        cfg.upsert_trusted_device(TrustedDevice {
            device_id: device_id.to_string(),
            device_name: if device_name.trim().is_empty() {
                "Android Device".to_string()
            } else {
                device_name.to_string()
            },
            cert_fingerprint_sha256: peer_cert_fp.to_ascii_lowercase(),
            paired_at_ms: now_ms(),
            last_known_ip: prev_ip,
        });
        self.store.save(&cfg)?;
        Ok(())
    }
}

fn reject(host_device_id: String, host_device_name: String, sas_pin: &str, reason: &str) -> PairResponse {
    PairResponse {
        accepted: false,
        reason: reason.to_string(),
        sas_pin: sas_pin.to_string(),
        host_device_id,
        host_device_name,
    }
}
