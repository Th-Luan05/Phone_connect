use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use phone_connect_core::proto::{VfsEntry, VfsErrorCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::vfs::VfsClient;
use crate::vfs_cache::VfsCache;

pub struct WebDavMountHandle {
    shutdown_tx: watch::Sender<bool>,
    mapped_drive: Option<String>,
}

impl WebDavMountHandle {
    pub async fn unmount(self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(drive) = self.mapped_drive {
            let _ = tokio::process::Command::new("net")
                .args(["use", &drive, "/delete", "/y"])
                .status()
                .await;
        }
    }
}

/// Starts a local-loopback WebDAV HTTP/1.1 bridge (`127.0.0.1:<port>`) backed by `VfsClient`
/// over the existing TLS 1.3 channel, and maps it via Windows WebClient (`net use`) when available.
pub async fn mount_phone_webdav(
    vfs: Arc<VfsClient>,
    cache: Arc<VfsCache>,
    _rt: tokio::runtime::Handle,
    device_name: &str,
    read_only: bool,
) -> Result<(WebDavMountHandle, String), String> {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .map_err(|e| format!("Không thể mở cổng WebDAV cục bộ: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| e.to_string())?
        .port();

    let device_key = device_name.to_string();
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    if let Ok((stream, _)) = accepted {
                        let vfs_clone = Arc::clone(&vfs);
                        let cache_clone = Arc::clone(&cache);
                        let dev_key = device_key.clone();
                        tokio::spawn(async move {
                            if let Err(e) = handle_http_conn(stream, vfs_clone, cache_clone, &dev_key, read_only).await {
                                debug!(error = %e, "Local WebDAV connection closed");
                            }
                        });
                    }
                }
            }
        }
    });

    let url = format!("http://127.0.0.1:{port}/");
    // Try mapping an automatic drive letter with Windows built-in WebClient
    let mapped_drive = try_map_windows_drive(&url).await;
    let display_target = mapped_drive
        .clone()
        .unwrap_or_else(|| format!(r"\\127.0.0.1@{port}\DavWWWRoot"));

    info!(url = %url, target = %display_target, "Started Windows local WebDAV bridge");
    Ok((
        WebDavMountHandle {
            shutdown_tx,
            mapped_drive,
        },
        display_target,
    ))
}

async fn try_map_windows_drive(url: &str) -> Option<String> {
    let out = tokio::process::Command::new("net")
        .args(["use", "*", url])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        warn!(stderr = %String::from_utf8_lossy(&out.stderr), "net use WebDAV mapping fell back to UNC path");
        return None;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    // Parse "Drive Z: is now connected to http://127.0.0.1:..."
    for token in stdout.split_whitespace() {
        if token.len() == 2 && token.ends_with(':') && token.chars().next().unwrap().is_ascii_alphabetic() {
            return Some(token.to_string());
        }
    }
    None
}

async fn handle_http_conn(
    mut stream: TcpStream,
    vfs: Arc<VfsClient>,
    cache: Arc<VfsCache>,
    device_key: &str,
    read_only: bool,
) -> std::io::Result<()> {
    let mut buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 4096];

    let header_end = loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            write_simple(&mut stream, "431 Request Header Fields Too Large", b"").await?;
            return Ok(());
        }
    };

    let head_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head_str.lines();
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_uppercase();
    let raw_target = parts.next().unwrap_or("/");

    let mut headers = std::collections::HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = buf[(header_end + 4)..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);

    let vfs_path = decode_url_path(raw_target);

    match method.as_str() {
        "OPTIONS" => {
            let resp = "HTTP/1.1 200 OK\r\nDAV: 1, 2\r\nMS-Author-Via: DAV\r\nAllow: OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, MKCOL, MOVE, LOCK, UNLOCK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(resp.as_bytes()).await?;
        }
        "PROPFIND" => {
            let depth = headers.get("depth").map(|s| s.as_str()).unwrap_or("1");
            handle_propfind(&mut stream, &vfs, &vfs_path, depth).await?;
        }
        "GET" | "HEAD" => {
            handle_get(&mut stream, &vfs, &cache, device_key, &vfs_path, method == "HEAD").await?;
        }
        "PUT" => {
            if read_only {
                write_simple(&mut stream, "403 Forbidden", b"Read-Only").await?;
            } else {
                match vfs.write(&vfs_path, 0, &body, true, true).await {
                    Ok(_) => write_simple(&mut stream, "201 Created", b"").await?,
                    Err(e) => write_vfs_error(&mut stream, e).await?,
                }
            }
        }
        "MKCOL" => {
            if read_only {
                write_simple(&mut stream, "403 Forbidden", b"Read-Only").await?;
            } else {
                match vfs.mkdir(&vfs_path).await {
                    Ok(_) => write_simple(&mut stream, "201 Created", b"").await?,
                    Err(e) => write_vfs_error(&mut stream, e).await?,
                }
            }
        }
        "DELETE" => {
            if read_only {
                write_simple(&mut stream, "403 Forbidden", b"Read-Only").await?;
            } else {
                match vfs.delete(&vfs_path, true).await {
                    Ok(()) => write_simple(&mut stream, "204 No Content", b"").await?,
                    Err(e) => write_vfs_error(&mut stream, e).await?,
                }
            }
        }
        "MOVE" => {
            if read_only {
                write_simple(&mut stream, "403 Forbidden", b"Read-Only").await?;
            } else if let Some(dest) = headers.get("destination") {
                let dest_path = extract_destination_path(dest);
                match vfs.rename(&vfs_path, &dest_path).await {
                    Ok(()) => write_simple(&mut stream, "201 Created", b"").await?,
                    Err(e) => write_vfs_error(&mut stream, e).await?,
                }
            } else {
                write_simple(&mut stream, "400 Bad Request", b"").await?;
            }
        }
        "LOCK" => {
            let xml = "<?xml version=\"1.0\" encoding=\"utf-8\"?><D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock><D:locktype><D:write/></D:locktype><D:lockscope><D:exclusive/></D:lockscope><D:depth>0</D:depth><D:timeout>Second-600</D:timeout><D:locktoken><D:href>opaquelocktoken:phone-connect</D:href></D:locktoken></D:activelock></D:lockdiscovery></D:prop>";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/xml; charset=utf-8\r\nLock-Token: <opaquelocktoken:phone-connect>\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                xml.len(),
                xml
            );
            stream.write_all(resp.as_bytes()).await?;
        }
        "UNLOCK" => {
            write_simple(&mut stream, "204 No Content", b"").await?;
        }
        _ => {
            write_simple(&mut stream, "405 Method Not Allowed", b"").await?;
        }
    }
    Ok(())
}

async fn handle_propfind(
    stream: &mut TcpStream,
    vfs: &VfsClient,
    vfs_path: &str,
    depth: &str,
) -> std::io::Result<()> {
    let self_entry = if vfs_path.is_empty() {
        VfsEntry {
            name: String::new(),
            is_dir: true,
            size_bytes: 0,
            modified_ms: 0,
            read_only: false,
        }
    } else {
        match vfs.stat(vfs_path).await {
            Ok(e) => e,
            Err(code) => return write_vfs_error(stream, code).await,
        }
    };

    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?><D:multistatus xmlns:D=\"DAV:\">");
    xml.push_str(&propfind_item_xml(vfs_path, &self_entry));

    if self_entry.is_dir && depth != "0" {
        if let Ok(entries) = vfs.list_dir(vfs_path).await {
            for e in entries {
                let child = if vfs_path.is_empty() {
                    e.name.clone()
                } else {
                    format!("{vfs_path}/{}", e.name)
                };
                xml.push_str(&propfind_item_xml(&child, &e));
            }
        }
    }
    xml.push_str("</D:multistatus>");

    let resp = format!(
        "HTTP/1.1 207 Multi-Status\r\nContent-Type: application/xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        xml.len(),
        xml
    );
    stream.write_all(resp.as_bytes()).await
}

async fn handle_get(
    stream: &mut TcpStream,
    vfs: &VfsClient,
    cache: &VfsCache,
    device_key: &str,
    vfs_path: &str,
    head_only: bool,
) -> std::io::Result<()> {
    let entry = match vfs.stat(vfs_path).await {
        Ok(e) => e,
        Err(code) => return write_vfs_error(stream, code).await,
    };
    if entry.is_dir {
        return write_simple(stream, "200 OK", b"").await;
    }

    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        entry.size_bytes
    );
    stream.write_all(head.as_bytes()).await?;
    if head_only {
        return Ok(());
    }

    let mut offset = 0u64;
    while offset < entry.size_bytes {
        let len = (entry.size_bytes - offset).min(1024 * 1024) as u32;
        match cache
            .read_range(
                vfs,
                device_key,
                vfs_path,
                entry.size_bytes,
                entry.modified_ms,
                offset,
                len,
                false,
            )
            .await
        {
            Ok(bytes) if !bytes.is_empty() => {
                stream.write_all(&bytes).await?;
                offset += bytes.len() as u64;
            }
            _ => break,
        }
    }
    Ok(())
}

fn propfind_item_xml(path: &str, entry: &VfsEntry) -> String {
    let encoded = encode_url_path(path, entry.is_dir);
    let rtype = if entry.is_dir {
        "<D:resourcetype><D:collection/></D:resourcetype>"
    } else {
        "<D:resourcetype/>"
    };
    format!(
        "<D:response><D:href>{encoded}</D:href><D:propstat><D:prop>{rtype}<D:getcontentlength>{}</D:getcontentlength></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>",
        entry.size_bytes
    )
}

async fn write_simple(stream: &mut TcpStream, status: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    if !body.is_empty() {
        stream.write_all(body).await?;
    }
    Ok(())
}

async fn write_vfs_error(stream: &mut TcpStream, code: VfsErrorCode) -> std::io::Result<()> {
    let status = match code {
        VfsErrorCode::VfsErrorNotFound => "404 Not Found",
        VfsErrorCode::VfsErrorPermissionDenied | VfsErrorCode::VfsErrorReadOnly => "403 Forbidden",
        VfsErrorCode::VfsErrorAlreadyExists => "405 Method Not Allowed",
        VfsErrorCode::VfsErrorNotEmpty => "409 Conflict",
        _ => "500 Internal Server Error",
    };
    write_simple(stream, status, b"").await
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn extract_destination_path(dest: &str) -> String {
    let path_part = if let Some(idx) = dest.find("://") {
        let after = &dest[(idx + 3)..];
        after.find('/').map(|s| &after[s..]).unwrap_or("/")
    } else {
        dest
    };
    decode_url_path(path_part)
}

fn decode_url_path(raw: &str) -> String {
    let no_query = raw.split('?').next().unwrap_or(raw);
    let mut bytes = Vec::with_capacity(no_query.len());
    let raw_bytes = no_query.as_bytes();
    let mut i = 0;
    while i < raw_bytes.len() {
        if raw_bytes[i] == b'%' && i + 2 < raw_bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&raw_bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    bytes.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        bytes.push(raw_bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&bytes)
        .trim_matches('/')
        .to_string()
}

fn encode_url_path(path: &str, is_dir: bool) -> String {
    if path.is_empty() {
        return "/".to_string();
    }
    let mut out = String::from("/");
    for (idx, seg) in path.split('/').enumerate() {
        if idx > 0 {
            out.push('/');
        }
        for &b in seg.as_bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    if is_dir && !out.ends_with('/') {
        out.push('/');
    }
    out
}
