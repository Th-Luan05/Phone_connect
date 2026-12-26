pub mod config;
pub mod discovery;
pub mod error;
pub mod file_transfer;
pub mod framing;
pub mod os;
pub mod pairing;
pub mod security;
pub mod server;

pub mod proto {
    include!(concat!(env!("OUT_DIR"), "/phone_connect.v1.rs"));
}

pub const PROTOCOL_VERSION: u32 = 1;
pub const DEFAULT_DISCOVERY_UDP_PORT: u16 = 45678;
pub const DEFAULT_CONTROL_PORT: u16 = 45679;
pub const DEFAULT_DATA_PORT: u16 = 45680;
pub const MDNS_SERVICE_TYPE: &str = "_phoneconnect._tcp.local.";
pub const MAX_CLIPBOARD_BYTES: usize = 1024 * 1024; // 1 MB
pub const MAX_CONTROL_FRAME_BYTES: usize = 4 * 1024 * 1024; // 4 MB
