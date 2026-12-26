use std::sync::{Arc, Once};

use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{ClientConfig, DigitallySignedStruct, DistinguishedName as TlsDistinguishedName, Error as TlsError, ServerConfig, SignatureScheme};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use sha2::{Digest, Sha256};

use crate::config::ConfigStore;
use crate::error::{CoreError, CoreResult};

const SAS_EXPORTER_LABEL: &[u8] = b"EXPORTER-phone-connect-sas-v1";

static INSTALL_CRYPTO: Once = Once::new();

pub fn ensure_crypto_provider() {
    INSTALL_CRYPTO.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

/// Computes lowercase hex SHA-256 fingerprint of a DER-encoded X.509 certificate.
pub fn cert_fingerprint_sha256(cert_der: &[u8]) -> String {
    let digest = Sha256::digest(cert_der);
    hex::encode(digest)
}

/// Computes a 6-digit Short Authentication String (SAS) PIN bound to the live TLS 1.3
/// session keying material (RFC 5705) and both peers' certificate fingerprints.
/// Both peers compute the exact same 6-digit code independently; an MITM cannot match it.
pub fn derive_sas_pin(
    tls_exporter_secret: &[u8; 32],
    fp_a: &str,
    fp_b: &str,
) -> String {
    let (first, second) = if fp_a <= fp_b {
        (fp_a, fp_b)
    } else {
        (fp_b, fp_a)
    };

    let mut hasher = Sha256::new();
    hasher.update(b"phone-connect-sas-v1:");
    hasher.update(tls_exporter_secret);
    hasher.update(b":");
    hasher.update(first.to_ascii_lowercase().as_bytes());
    hasher.update(b":");
    hasher.update(second.to_ascii_lowercase().as_bytes());
    let digest = hasher.finalize();

    let num = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) % 1_000_000;
    format!("{num:06}")
}

/// Extracts 32 bytes of TLS 1.3 exporter keying material from a server or client connection.
pub fn export_sas_material_server(conn: &rustls::ServerConnection) -> CoreResult<[u8; 32]> {
    let mut out = [0u8; 32];
    conn.export_keying_material(&mut out, SAS_EXPORTER_LABEL, None)
        .map_err(|e| CoreError::Tls(format!("export_keying_material failed: {e}")))?;
    Ok(out)
}

pub fn export_sas_material_client(conn: &rustls::ClientConnection) -> CoreResult<[u8; 32]> {
    let mut out = [0u8; 32];
    conn.export_keying_material(&mut out, SAS_EXPORTER_LABEL, None)
        .map_err(|e| CoreError::Tls(format!("export_keying_material failed: {e}")))?;
    Ok(out)
}

/// Self-signed ECDSA P-256 TLS identity for a device (persisted as `cert.pem` + `key.pem`).
/// Uses ECDSA P-256 (`secp256r1`) for universal TLS 1.3 compatibility with Android 12+ BoringSSL/Conscrypt.
#[derive(Debug, Clone)]
pub struct DeviceIdentity {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
    pub fingerprint_sha256: String,
}

impl DeviceIdentity {
    /// Generates a new ECDSA P-256 self-signed certificate.
    pub fn generate(device_id: &str, device_name: &str) -> CoreResult<Self> {
        let key_pair = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
            .map_err(|e| CoreError::Certificate(format!("ECDSA P-256 keygen failed: {e}")))?;

        let mut params = CertificateParams::new(vec![
            "localhost".to_string(),
            format!("{device_id}.phoneconnect.local"),
        ])
        .map_err(|e| CoreError::Certificate(e.to_string()))?;

        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, device_name);
        dn.push(DnType::OrganizationName, "PhoneConnect");
        params.distinguished_name = dn;

        let cert = params
            .self_signed(&key_pair)
            .map_err(|e| CoreError::Certificate(format!("self_signed failed: {e}")))?;

        let cert_der = cert.der().to_vec();
        let cert_pem = cert.pem();
        let key_pem = key_pair.serialize_pem();
        let fingerprint_sha256 = cert_fingerprint_sha256(&cert_der);

        Ok(Self {
            cert_pem,
            key_pem,
            cert_der,
            fingerprint_sha256,
        })
    }

    /// Loads existing `cert.pem` + `key.pem` from `ConfigStore`, or generates and persists them.
    pub fn load_or_generate(store: &ConfigStore, device_id: &str, device_name: &str) -> CoreResult<Self> {
        std::fs::create_dir_all(store.dir())?;
        let cert_path = store.cert_path();
        let key_path = store.key_path();

        if cert_path.exists() && key_path.exists() {
            let cert_pem = std::fs::read_to_string(&cert_path)?;
            let key_pem = std::fs::read_to_string(&key_path)?;
            let cert_der = CertificateDer::from_pem_slice(cert_pem.as_bytes())
                .map_err(|e| CoreError::Certificate(format!("invalid cert.pem: {e}")))?
                .to_vec();
            let private_key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
                .map_err(|e| CoreError::Certificate(format!("invalid key.pem: {e}")))?;

            // Migrate legacy Ed25519 keys to ECDSA P-256 (Android 12 BoringSSL does not advertise Ed25519 in TLS 1.3).
            let signing_key = rustls::crypto::aws_lc_rs::sign::any_supported_type(&private_key)
                .map_err(|e| CoreError::Certificate(format!("unsupported private key: {e}")))?;
            if signing_key.algorithm() != rustls::SignatureAlgorithm::ED25519 {
                let fingerprint_sha256 = cert_fingerprint_sha256(&cert_der);
                return Ok(Self {
                    cert_pem,
                    key_pem,
                    cert_der,
                    fingerprint_sha256,
                });
            }
            tracing::warn!("Migrating legacy Ed25519 TLS certificate to ECDSA P-256 for Android 12 compatibility");
        }

        let identity = Self::generate(device_id, device_name)?;
        std::fs::write(&cert_path, &identity.cert_pem)?;
        std::fs::write(&key_path, &identity.key_pem)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
        }

        Ok(identity)
    }

    pub fn cert_chain(&self) -> Vec<CertificateDer<'static>> {
        vec![CertificateDer::from(self.cert_der.clone())]
    }

    pub fn private_key(&self) -> CoreResult<PrivateKeyDer<'static>> {
        PrivateKeyDer::from_pem_slice(self.key_pem.as_bytes())
            .map_err(|e| CoreError::Certificate(format!("failed parsing private key PEM: {e}")))
    }

    /// Builds a TLS 1.3-only `ServerConfig` that requires a client certificate
    /// and validates the handshake signature while delegating trust/pinning to the application layer
    /// (allowing both already-trusted devices and active QR/PIN pairing flows).
    pub fn build_server_config(&self) -> CoreResult<Arc<ServerConfig>> {
        ensure_crypto_provider();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier = Arc::new(SelfSignedClientCertVerifier {
            provider: Arc::clone(&provider),
        });

        let config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| CoreError::Tls(e.to_string()))?
            .with_client_cert_verifier(verifier)
            .with_single_cert(self.cert_chain(), self.private_key()?)
            .map_err(|e| CoreError::Tls(e.to_string()))?;

        Ok(Arc::new(config))
    }

    /// Builds a TLS 1.3-only `ClientConfig` with mutual TLS client authentication.
    /// If `expected_server_fingerprint` is `Some(hex)`, the handshake fails unless the
    /// server certificate's SHA-256 fingerprint matches (certificate pinning).
    /// Pass `None` only during PIN SAS pairing (where user compares the 6-digit SAS code).
    pub fn build_client_config(
        &self,
        expected_server_fingerprint: Option<String>,
    ) -> CoreResult<Arc<ClientConfig>> {
        ensure_crypto_provider();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier = Arc::new(PinnedOrTofuServerCertVerifier {
            expected_fingerprint: expected_server_fingerprint.map(|s| s.to_ascii_lowercase()),
            provider: Arc::clone(&provider),
        });

        let config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| CoreError::Tls(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(self.cert_chain(), self.private_key()?)
            .map_err(|e| CoreError::Tls(e.to_string()))?;

        Ok(Arc::new(config))
    }
}

/// Accepts self-signed client certificates after verifying cryptographic proof-of-possession
/// (TLS handshake signature). Authorization (trusted list vs active pairing) happens immediately
/// after the handshake using the verified leaf certificate's SHA-256 fingerprint.
#[derive(Debug)]
struct SelfSignedClientCertVerifier {
    provider: Arc<CryptoProvider>,
}

impl ClientCertVerifier for SelfSignedClientCertVerifier {
    fn root_hint_subjects(&self) -> &[TlsDistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        if end_entity.as_ref().is_empty() {
            return Err(TlsError::NoCertificatesPresented);
        }
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }
}

/// Verifies self-signed server certificates by SHA-256 fingerprint pinning (when known, e.g.,
/// from QR code or saved trusted list), or allows TOFU during interactive SAS PIN pairing.
#[derive(Debug)]
struct PinnedOrTofuServerCertVerifier {
    expected_fingerprint: Option<String>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedOrTofuServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        if end_entity.as_ref().is_empty() {
            return Err(TlsError::NoCertificatesPresented);
        }
        if let Some(expected) = &self.expected_fingerprint {
            let actual = cert_fingerprint_sha256(end_entity.as_ref());
            if actual != *expected {
                return Err(TlsError::General(format!(
                    "server certificate fingerprint mismatch: expected {expected}, got {actual}"
                )));
            }
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn identity_persists_and_keeps_same_fingerprint() {
        let dir = tempdir().unwrap();
        let store = ConfigStore::new(dir.path());

        let id1 = DeviceIdentity::load_or_generate(&store, "dev-1", "Fedora Laptop").unwrap();
        assert_eq!(id1.fingerprint_sha256.len(), 64);

        let id2 = DeviceIdentity::load_or_generate(&store, "dev-1", "Fedora Laptop").unwrap();
        assert_eq!(id1.fingerprint_sha256, id2.fingerprint_sha256);
        assert_eq!(id1.cert_der, id2.cert_der);
    }

    #[test]
    fn sas_pin_is_symmetric_and_six_digits() {
        let secret = [0x42u8; 32];
        let p1 = derive_sas_pin(&secret, "aaaa", "bbbb");
        let p2 = derive_sas_pin(&secret, "bbbb", "aaaa");
        assert_eq!(p1, p2);
        assert_eq!(p1.len(), 6);
        assert!(p1.chars().all(|c| c.is_ascii_digit()));
    }
}
