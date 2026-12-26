use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::{CoreError, CoreResult};
use crate::MAX_CONTROL_FRAME_BYTES;

/// Writes a length-prefixed Protobuf message:
/// `[4-byte big-endian u32 length][protobuf payload]`.
pub async fn write_frame<W, M>(writer: &mut W, msg: &M) -> CoreResult<()>
where
    W: AsyncWrite + Unpin,
    M: Message,
{
    let len = msg.encoded_len();
    if len > MAX_CONTROL_FRAME_BYTES {
        return Err(CoreError::FrameTooLarge {
            size: len,
            max: MAX_CONTROL_FRAME_BYTES,
        });
    }

    let mut buf = Vec::with_capacity(4 + len);
    buf.extend_from_slice(&(len as u32).to_be_bytes());
    msg.encode(&mut buf)?;

    writer.write_all(&buf).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads a length-prefixed Protobuf message from an async stream.
pub async fn read_frame<R, M>(reader: &mut R) -> CoreResult<M>
where
    R: AsyncRead + Unpin,
    M: Message + Default,
{
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;

    if len > MAX_CONTROL_FRAME_BYTES {
        return Err(CoreError::FrameTooLarge {
            size: len,
            max: MAX_CONTROL_FRAME_BYTES,
        });
    }

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    Ok(M::decode(payload.as_slice())?)
}

/// Validates and sanitizes a relative path sent by a peer for File Transfer,
/// rejecting absolute paths, drive prefixes, and `..` traversal components.
pub fn sanitize_relative_path(raw: &str) -> CoreResult<std::path::PathBuf> {
    use std::path::{Component, Path, PathBuf};

    if raw.is_empty() {
        return Err(CoreError::InvalidPath(raw.to_string()));
    }

    let normalized = raw.replace('\\', "/");
    let path = Path::new(&normalized);
    let mut clean = PathBuf::new();

    for comp in path.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(CoreError::InvalidPath(raw.to_string()));
            }
        }
    }

    if clean.as_os_str().is_empty() {
        return Err(CoreError::InvalidPath(raw.to_string()));
    }

    Ok(clean)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{envelope, Envelope, MouseEvent, MouseMove, mouse_event};

    #[tokio::test]
    async fn roundtrip_envelope_frame() {
        let original = Envelope {
            id: 42,
            timestamp_ms: 1_700_000_000_000,
            payload: Some(envelope::Payload::MouseEvent(MouseEvent {
                event: Some(mouse_event::Event::Move(MouseMove {
                    dx: 12.5,
                    dy: -4.25,
                })),
            })),
        };

        let mut wire = Vec::new();
        write_frame(&mut wire, &original).await.unwrap();

        let mut cursor = std::io::Cursor::new(wire);
        let decoded: Envelope = read_frame(&mut cursor).await.unwrap();
        assert_eq!(original, decoded);
    }

    #[test]
    fn sanitize_path_allows_nested_folders_and_blocks_traversal() {
        assert_eq!(
            sanitize_relative_path("Photos/2026/img.jpg").unwrap(),
            std::path::PathBuf::from("Photos/2026/img.jpg")
        );
        assert!(sanitize_relative_path("../secret.txt").is_err());
        assert!(sanitize_relative_path("a/../../etc/passwd").is_err());
        assert!(sanitize_relative_path("/etc/passwd").is_err());
        assert!(sanitize_relative_path("").is_err());
    }
}
