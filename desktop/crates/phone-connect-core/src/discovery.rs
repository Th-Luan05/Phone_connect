use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::{broadcast, watch, RwLock};
use tracing::{debug, info, warn};

use crate::config::now_ms;
use crate::error::{CoreError, CoreResult};
use crate::{MDNS_SERVICE_TYPE, PROTOCOL_VERSION};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum DiscoverySource {
    Mdns,
    UdpBroadcast,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalDiscoveryInfo {
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub control_port: u16,
    pub data_port: u16,
    pub cert_fingerprint_sha256: String,
    pub udp_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredPeer {
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub addresses: Vec<IpAddr>,
    pub control_port: u16,
    pub data_port: u16,
    pub cert_fingerprint_sha256: String,
    pub protocol_version: u32,
    pub last_seen_ms: u64,
    pub via: DiscoverySource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum UdpDiscoveryPacket {
    Probe {
        device_id: String,
        protocol_version: u32,
    },
    Announce {
        device_id: String,
        device_name: String,
        platform: String,
        control_port: u16,
        data_port: u16,
        cert_fingerprint_sha256: String,
        protocol_version: u32,
    },
    ConnectSignal {
        device_id: String,
        device_name: String,
        platform: String,
        control_port: u16,
        data_port: u16,
        cert_fingerprint_sha256: String,
        protocol_version: u32,
        #[serde(default)]
        force_switch: bool,
    },
}

/// Returns non-loopback, non-link-local IPv4 addresses of this machine (falling back to 127.0.0.1).
pub fn local_lan_ipv4_addrs() -> Vec<Ipv4Addr> {
    let mut addrs = Vec::new();
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for iface in ifaces {
            if let IpAddr::V4(v4) = iface.ip() {
                if !v4.is_loopback() && !v4.is_link_local() && !v4.is_unspecified() {
                    if !addrs.contains(&v4) {
                        addrs.push(v4);
                    }
                }
            }
        }
    }
    if addrs.is_empty() {
        addrs.push(Ipv4Addr::LOCALHOST);
    }
    addrs
}

pub fn current_platform_label() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "linux")]
    {
        "linux_wayland"
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        "desktop"
    }
}

/// Dual-stack LAN discovery combining mDNS/DNS-SD (`_phoneconnect._tcp.local.`)
/// and UDP Broadcast fallback.
pub struct DiscoveryService {
    local: LocalDiscoveryInfo,
    udp_socket: Arc<UdpSocket>,
    peers: Arc<RwLock<HashMap<String, DiscoveredPeer>>>,
    events_tx: broadcast::Sender<DiscoveredPeer>,
    shutdown_tx: watch::Sender<bool>,
    mdns: Option<ServiceDaemon>,
    mdns_fullname: Option<String>,
}

impl DiscoveryService {
    /// Starts mDNS advertiser/browser (best-effort) and UDP broadcast responder/listener.
    pub async fn start(local: LocalDiscoveryInfo, enable_mdns: bool) -> CoreResult<Self> {
        let udp_socket = Arc::new(bind_udp_discovery_socket(local.udp_port)?);
        let peers = Arc::new(RwLock::new(HashMap::new()));
        let (events_tx, _) = broadcast::channel(64);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        // Spawn UDP listener / responder
        {
            let sock = Arc::clone(&udp_socket);
            let peers = Arc::clone(&peers);
            let events_tx = events_tx.clone();
            let local_clone = local.clone();
            let mut rx = shutdown_rx.clone();

            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                loop {
                    tokio::select! {
                        changed = rx.changed() => {
                            if changed.is_err() || *rx.borrow() {
                                break;
                            }
                        }
                        recv = sock.recv_from(&mut buf) => {
                            match recv {
                                Ok((n, src)) => {
                                    handle_udp_datagram(
                                        &sock,
                                        &local_clone,
                                        &peers,
                                        &events_tx,
                                        &buf[..n],
                                        src,
                                    ).await;
                                }
                                Err(e) => {
                                    warn!(error = %e, "UDP discovery recv error");
                                }
                            }
                        }
                    }
                }
            });
        }

        // Start mDNS daemon (advertise + browse)
        let (mdns, mdns_fullname) = if enable_mdns {
            match start_mdns(&local, Arc::clone(&peers), events_tx.clone(), shutdown_rx) {
                Ok((daemon, fullname)) => (Some(daemon), Some(fullname)),
                Err(e) => {
                    warn!(error = %e, "mDNS unavailable; continuing with UDP Broadcast fallback");
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        Ok(Self {
            local,
            udp_socket,
            peers,
            events_tx,
            shutdown_tx,
            mdns,
            mdns_fullname,
        })
    }

    pub fn udp_local_addr(&self) -> CoreResult<SocketAddr> {
        Ok(self.udp_socket.local_addr()?)
    }

    /// Broadcasts a UDP discovery probe across the LAN (`255.255.255.255:<udp_port>`).
    pub async fn send_udp_probe(&self) -> CoreResult<()> {
        let target = SocketAddr::from((Ipv4Addr::BROADCAST, self.local.udp_port));
        self.send_udp_probe_to(target).await
    }

    /// Sends a UDP discovery probe directly to a specific address (useful for directed scan/tests).
    pub async fn send_udp_probe_to(&self, target: SocketAddr) -> CoreResult<()> {
        let packet = UdpDiscoveryPacket::Probe {
            device_id: self.local.device_id.clone(),
            protocol_version: PROTOCOL_VERSION,
        };
        let bytes = serde_json::to_vec(&packet)?;
        self.udp_socket.send_to(&bytes, target).await?;
        Ok(())
    }

    /// Broadcasts an unsolicited UDP announce packet across the LAN.
    pub async fn send_udp_announce(&self) -> CoreResult<()> {
        let target = SocketAddr::from((Ipv4Addr::BROADCAST, self.local.udp_port));
        let packet = make_announce_packet(&self.local);
        let bytes = serde_json::to_vec(&packet)?;
        self.udp_socket.send_to(&bytes, target).await?;
        Ok(())
    }

    /// Sends a PC-initiated `ConnectSignal` to paired phones via LAN UDP Broadcast
    /// AND directed UDP Unicast to each last-known phone IP (for reliable wake through Doze).
    pub async fn send_connect_signal(
        &self,
        force_switch: bool,
        target_ips: &[IpAddr],
        device_name_override: Option<&str>,
    ) -> CoreResult<()> {
        let packet = make_connect_signal_packet(&self.local, force_switch, device_name_override);
        let bytes = serde_json::to_vec(&packet)?;

        let broadcast_target = SocketAddr::from((Ipv4Addr::BROADCAST, self.local.udp_port));
        if let Err(e) = self.udp_socket.send_to(&bytes, broadcast_target).await {
            debug!(error = %e, "UDP broadcast ConnectSignal failed");
        }

        for ip in target_ips {
            if let IpAddr::V4(v4) = ip {
                let target = SocketAddr::from((*v4, self.local.udp_port));
                if let Err(e) = self.udp_socket.send_to(&bytes, target).await {
                    debug!(target = %target, error = %e, "UDP unicast ConnectSignal failed");
                }
            }
        }
        Ok(())
    }

    /// Sends a `ConnectSignal` directly to a specific socket address (useful for tests/directed wake).
    pub async fn send_connect_signal_to(
        &self,
        target: SocketAddr,
        force_switch: bool,
    ) -> CoreResult<()> {
        let packet = make_connect_signal_packet(&self.local, force_switch, None);
        let bytes = serde_json::to_vec(&packet)?;
        self.udp_socket.send_to(&bytes, target).await?;
        Ok(())
    }

    pub async fn peers(&self) -> Vec<DiscoveredPeer> {
        self.peers.read().await.values().cloned().collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<DiscoveredPeer> {
        self.events_tx.subscribe()
    }

    pub fn shutdown(self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(daemon) = self.mdns {
            if let Some(fullname) = self.mdns_fullname {
                let _ = daemon.unregister(&fullname);
            }
            let _ = daemon.shutdown();
        }
    }
}

fn bind_udp_discovery_socket(port: u16) -> CoreResult<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_broadcast(true)?;
    socket.set_nonblocking(true)?;
    let addr = SocketAddr::from((Ipv4Addr::UNSPECIFIED, port));
    socket.bind(&addr.into())?;
    let std_sock: std::net::UdpSocket = socket.into();
    Ok(UdpSocket::from_std(std_sock)?)
}

fn make_announce_packet(local: &LocalDiscoveryInfo) -> UdpDiscoveryPacket {
    UdpDiscoveryPacket::Announce {
        device_id: local.device_id.clone(),
        device_name: local.device_name.clone(),
        platform: local.platform.clone(),
        control_port: local.control_port,
        data_port: local.data_port,
        cert_fingerprint_sha256: local.cert_fingerprint_sha256.clone(),
        protocol_version: PROTOCOL_VERSION,
    }
}

fn make_connect_signal_packet(
    local: &LocalDiscoveryInfo,
    force_switch: bool,
    device_name_override: Option<&str>,
) -> UdpDiscoveryPacket {
    UdpDiscoveryPacket::ConnectSignal {
        device_id: local.device_id.clone(),
        device_name: device_name_override
            .map(ToString::to_string)
            .unwrap_or_else(|| local.device_name.clone()),
        platform: local.platform.clone(),
        control_port: local.control_port,
        data_port: local.data_port,
        cert_fingerprint_sha256: local.cert_fingerprint_sha256.clone(),
        protocol_version: PROTOCOL_VERSION,
        force_switch,
    }
}

async fn handle_udp_datagram(
    sock: &UdpSocket,
    local: &LocalDiscoveryInfo,
    peers: &Arc<RwLock<HashMap<String, DiscoveredPeer>>>,
    events_tx: &broadcast::Sender<DiscoveredPeer>,
    data: &[u8],
    src: SocketAddr,
) {
    let Ok(packet) = serde_json::from_slice::<UdpDiscoveryPacket>(data) else {
        return;
    };

    match packet {
        UdpDiscoveryPacket::Probe { device_id, .. } => {
            if device_id == local.device_id {
                return;
            }
            debug!(from = %src, peer_id = %device_id, "Received UDP discovery probe");
            let reply = make_announce_packet(local);
            if let Ok(bytes) = serde_json::to_vec(&reply) {
                let _ = sock.send_to(&bytes, src).await;
            }
        }
        UdpDiscoveryPacket::Announce {
            device_id,
            device_name,
            platform,
            control_port,
            data_port,
            cert_fingerprint_sha256,
            protocol_version,
        }
        | UdpDiscoveryPacket::ConnectSignal {
            device_id,
            device_name,
            platform,
            control_port,
            data_port,
            cert_fingerprint_sha256,
            protocol_version,
            ..
        } => {
            if device_id == local.device_id {
                return;
            }
            let peer = DiscoveredPeer {
                device_id: device_id.clone(),
                device_name,
                platform,
                addresses: vec![src.ip()],
                control_port,
                data_port,
                cert_fingerprint_sha256,
                protocol_version,
                last_seen_ms: now_ms(),
                via: DiscoverySource::UdpBroadcast,
            };
            peers.write().await.insert(device_id, peer.clone());
            let _ = events_tx.send(peer);
        }
    }
}

fn start_mdns(
    local: &LocalDiscoveryInfo,
    peers: Arc<RwLock<HashMap<String, DiscoveredPeer>>>,
    events_tx: broadcast::Sender<DiscoveredPeer>,
    mut shutdown_rx: watch::Receiver<bool>,
) -> CoreResult<(ServiceDaemon, String)> {
    let daemon = ServiceDaemon::new().map_err(|e| CoreError::Discovery(e.to_string()))?;

    let short_id: String = local.device_id.chars().take(8).collect();
    let instance_name = format!(
        "{}-{}",
        sanitize_mdns_label(&local.device_name),
        if short_id.is_empty() { "host" } else { &short_id }
    );
    let host_name = format!("{}.local.", sanitize_mdns_label(&instance_name));

    let ips: Vec<IpAddr> = local_lan_ipv4_addrs().into_iter().map(IpAddr::V4).collect();
    let mut properties = HashMap::new();
    properties.insert("device_id".to_string(), local.device_id.clone());
    properties.insert("device_name".to_string(), local.device_name.clone());
    properties.insert("platform".to_string(), local.platform.clone());
    properties.insert("proto_ver".to_string(), PROTOCOL_VERSION.to_string());
    properties.insert("data_port".to_string(), local.data_port.to_string());
    properties.insert("cert_fp".to_string(), local.cert_fingerprint_sha256.clone());

    let service_info = ServiceInfo::new(
        MDNS_SERVICE_TYPE,
        &instance_name,
        &host_name,
        ips.as_slice(),
        local.control_port,
        Some(properties),
    )
    .map_err(|e| CoreError::Discovery(e.to_string()))?;

    let fullname = service_info.get_fullname().to_string();
    daemon
        .register(service_info)
        .map_err(|e| CoreError::Discovery(e.to_string()))?;

    info!(fullname = %fullname, port = local.control_port, "mDNS service registered");

    let receiver = daemon
        .browse(MDNS_SERVICE_TYPE)
        .map_err(|e| CoreError::Discovery(e.to_string()))?;

    let self_id = local.device_id.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                event = receiver.recv_async() => {
                    match event {
                        Ok(ServiceEvent::ServiceResolved(info)) => {
                            let props = info.get_properties();
                            let Some(device_id) = props.get_property_val_str("device_id") else {
                                continue;
                            };
                            if device_id == self_id {
                                continue;
                            }
                            let device_name = props
                                .get_property_val_str("device_name")
                                .unwrap_or(info.get_fullname())
                                .to_string();
                            let platform = props
                                .get_property_val_str("platform")
                                .unwrap_or("unknown")
                                .to_string();
                            let cert_fp = props
                                .get_property_val_str("cert_fp")
                                .unwrap_or("")
                                .to_string();
                            let data_port = props
                                .get_property_val_str("data_port")
                                .and_then(|v| v.parse::<u16>().ok())
                                .unwrap_or(0);
                            let protocol_version = props
                                .get_property_val_str("proto_ver")
                                .and_then(|v| v.parse::<u32>().ok())
                                .unwrap_or(1);
                            let addresses: Vec<IpAddr> = info
                                .get_addresses_v4()
                                .into_iter()
                                .map(|ip| IpAddr::V4(*ip))
                                .collect();

                            let peer = DiscoveredPeer {
                                device_id: device_id.to_string(),
                                device_name,
                                platform,
                                addresses,
                                control_port: info.get_port(),
                                data_port,
                                cert_fingerprint_sha256: cert_fp,
                                protocol_version,
                                last_seen_ms: now_ms(),
                                via: DiscoverySource::Mdns,
                            };
                            peers.write().await.insert(device_id.to_string(), peer.clone());
                            let _ = events_tx.send(peer);
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
            }
        }
    });

    Ok((daemon, fullname))
}

fn sanitize_mdns_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "phoneconnect".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn udp_discovery_probe_and_announce_roundtrip() {
        let host = DiscoveryService::start(
            LocalDiscoveryInfo {
                device_id: "host-1".into(),
                device_name: "Fedora Desktop".into(),
                platform: "linux_wayland".into(),
                control_port: 45679,
                data_port: 45680,
                cert_fingerprint_sha256: "aabbcc".into(),
                udp_port: 0,
            },
            false,
        )
        .await
        .unwrap();

        let scanner = DiscoveryService::start(
            LocalDiscoveryInfo {
                device_id: "phone-1".into(),
                device_name: "Android 12".into(),
                platform: "android".into(),
                control_port: 0,
                data_port: 0,
                cert_fingerprint_sha256: "ddeeff".into(),
                udp_port: 0,
            },
            false,
        )
        .await
        .unwrap();

        let mut events = scanner.subscribe();
        let host_port = host.udp_local_addr().unwrap().port();
        scanner
            .send_udp_probe_to(SocketAddr::from((Ipv4Addr::LOCALHOST, host_port)))
            .await
            .unwrap();

        let discovered = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();

        assert_eq!(discovered.device_id, "host-1");
        assert_eq!(discovered.device_name, "Fedora Desktop");
        assert_eq!(discovered.control_port, 45679);
        assert_eq!(discovered.cert_fingerprint_sha256, "aabbcc");
        assert_eq!(discovered.via, DiscoverySource::UdpBroadcast);

        scanner.shutdown();
        host.shutdown();
    }

    #[tokio::test]
    async fn udp_connect_signal_unicast_roundtrip() {
        let host = DiscoveryService::start(
            LocalDiscoveryInfo {
                device_id: "pc-signal".into(),
                device_name: "Fedora Workstation".into(),
                platform: "linux_wayland".into(),
                control_port: 45679,
                data_port: 45680,
                cert_fingerprint_sha256: "112233".into(),
                udp_port: 0,
            },
            false,
        )
        .await
        .unwrap();

        let phone_listener = DiscoveryService::start(
            LocalDiscoveryInfo {
                device_id: "phone-passive".into(),
                device_name: "Pixel".into(),
                platform: "android".into(),
                control_port: 0,
                data_port: 0,
                cert_fingerprint_sha256: "445566".into(),
                udp_port: 0,
            },
            false,
        )
        .await
        .unwrap();

        let mut events = phone_listener.subscribe();
        let phone_port = phone_listener.udp_local_addr().unwrap().port();
        host.send_connect_signal_to(SocketAddr::from((Ipv4Addr::LOCALHOST, phone_port)), true)
            .await
            .unwrap();

        let discovered = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(discovered.device_id, "pc-signal");
        assert_eq!(discovered.device_name, "Fedora Workstation");
        assert_eq!(discovered.control_port, 45679);

        phone_listener.shutdown();
        host.shutdown();
    }
}
