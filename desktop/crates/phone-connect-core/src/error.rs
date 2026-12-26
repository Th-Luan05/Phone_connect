use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Protobuf decode error: {0}")]
    ProtoDecode(#[from] prost::DecodeError),

    #[error("Protobuf encode error: {0}")]
    ProtoEncode(#[from] prost::EncodeError),

    #[error("TLS error: {0}")]
    Tls(String),

    #[error("Certificate error: {0}")]
    Certificate(String),

    #[error("Discovery error: {0}")]
    Discovery(String),

    #[error("Pairing error: {0}")]
    Pairing(String),

    #[error("Unauthorized peer: {0}")]
    Unauthorized(String),

    #[error("Frame too large: {size} bytes (max {max})")]
    FrameTooLarge { size: usize, max: usize },

    #[error("Invalid path (path traversal rejected): {0}")]
    InvalidPath(String),

    #[error("Feature disabled by host policy: {0}")]
    PolicyDenied(String),

    #[error("OS backend error: {0}")]
    OsBackend(String),

    #[error("Not supported on this platform: {0}")]
    Unsupported(&'static str),
}

pub type CoreResult<T> = Result<T, CoreError>;
