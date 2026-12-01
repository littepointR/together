//! 组网配置。

use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;

pub use crate::discovery::MdnsMode;

/// Preferred QUIC UDP / Low TCP port. Actual ports are announced independently.
pub const DEFAULT_PORT: u16 = 47490;

/// 组网配置。
#[derive(Clone, Debug)]
pub struct NetworkConfig {
    /// 数据目录：设备密钥、组名单、历史地址。
    pub data_dir: PathBuf,
    /// 设备名（首次启动时使用；之后以组名单里的名字为准，改名用 `rename_device`）。
    pub device_name: String,
    /// `"macos"` / `"windows"` / …
    pub os: String,
    /// 监听地址。默认 `0.0.0.0`；测试用 `127.0.0.1`。
    pub bind_ip: IpAddr,
    /// QUIC 端口（交互连接）；发现端口 = 端口 + 1。
    pub port: u16,
    /// Legacy configuration retained for source compatibility. The link layer
    /// prefers `port` for Low TCP and advertises the actual port via Low::Info.
    pub bulk_port: u16,
    /// Enables activity-gated TCP Low pacing. Both neighbors
    /// must agree to disable this policy. This is not the current activity state.
    pub bulk_pacing: bool,
    pub mdns: MdnsMode,
    /// UDP 广播信标。
    pub beacon: bool,
    /// 信标广播到哪些端口（除了本机的发现端口）。默认 47491；同机多实例时可列出其他实例的发现端口。
    pub beacon_ports: Vec<u16>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        let port = std::env::var("OINK_PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(DEFAULT_PORT);
        let bulk_port = if port == 0 { 0 } else { port.saturating_add(2) };
        let bind_ip = match std::env::var("OINK_BIND_LOCALHOST").ok().as_deref() {
            Some("1" | "true") => IpAddr::V4(Ipv4Addr::LOCALHOST),
            _ => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        };
        let mdns = match std::env::var("OINK_MDNS").ok().as_deref() {
            Some("off" | "none" | "0") => MdnsMode::Off,
            Some("builtin") => MdnsMode::Builtin,
            _ => MdnsMode::System,
        };
        let beacon = !matches!(
            std::env::var("OINK_BEACON").ok().as_deref(),
            Some("0" | "off" | "false")
        );
        let beacon_ports = match std::env::var("OINK_BEACON_PORTS").ok() {
            Some(raw) => raw
                .split(',')
                .filter_map(|part| part.trim().parse::<u16>().ok())
                .collect(),
            None => {
                if port == 0 {
                    Vec::new()
                } else {
                    vec![port.saturating_add(1)]
                }
            }
        };
        let device_name = std::env::var("OINK_DEVICE_NAME")
            .ok()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(default_device_name);

        Self {
            data_dir: oink_foundation::paths::data_dir(),
            device_name,
            os: std::env::consts::OS.to_string(),
            bind_ip,
            port,
            bulk_port,
            bulk_pacing: true,
            mdns,
            beacon,
            beacon_ports,
        }
    }
}

impl NetworkConfig {
    pub fn discovery_port(&self) -> u16 {
        // Port 0 requests an ephemeral socket for every listener, including
        // isolated backend launch checks. Adding one would bind privileged port 1.
        if self.port == 0 { 0 } else { self.port.wrapping_add(1) }
    }
}

/// 主机名（去掉 `.local` 等后缀）。
pub fn default_device_name() -> String {
    let h = gethostname::gethostname().to_string_lossy().into_owned();
    let h = h.strip_suffix(".local").unwrap_or(&h).to_string();
    if h.is_empty() { "Together device".into() } else { h }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ephemeral_network_port_also_isolates_discovery() {
        let mut config = super::NetworkConfig {
            port: 0,
            ..Default::default()
        };
        assert_eq!(config.discovery_port(), 0);
        config.port = super::DEFAULT_PORT;
        assert_eq!(config.discovery_port(), super::DEFAULT_PORT + 1);
    }
}
