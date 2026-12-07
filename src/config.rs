use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub sip: SipConfig,
    #[serde(default)]
    pub fax: FaxConfig,
    #[serde(default)]
    pub web: WebConfig,
    #[serde(default)]
    pub storage: StorageConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            sip: SipConfig::default(),
            fax: FaxConfig::default(),
            web: WebConfig::default(),
            storage: StorageConfig::default(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        let cfg: Config = toml::from_str(&raw)?;
        Ok(cfg)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SipConfig {
    /// Local UDP bind address for SIP signaling, e.g. "0.0.0.0:5060"
    #[serde(default = "default_sip_bind")]
    pub bind_addr: String,
    /// Public/advertised IP or hostname for Contact/Via/SDP (defaults to bind IP if 0.0.0.0 -> 127.0.0.1)
    pub public_ip: Option<String>,
    /// SIP Registrar / Proxy host:port, e.g. "sip.example.com:5060"
    #[serde(default = "default_registrar")]
    pub registrar: String,
    /// SIP domain (defaults to registrar host)
    pub domain: Option<String>,
    /// SIP username / extension
    #[serde(default = "default_username")]
    pub username: String,
    /// SIP auth password
    #[serde(default)]
    pub password: String,
    /// Optional auth username (defaults to username)
    pub auth_username: Option<String>,
    /// Display name in From/Contact
    #[serde(default = "default_display_name")]
    pub display_name: String,
    /// Registration expiry in seconds
    #[serde(default = "default_register_expires")]
    pub register_expires: u32,
    /// Whether to actively send REGISTER on startup
    #[serde(default = "default_true")]
    pub register_enabled: bool,
}

impl Default for SipConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_sip_bind(),
            public_ip: None,
            registrar: default_registrar(),
            domain: None,
            username: default_username(),
            password: String::new(),
            auth_username: None,
            display_name: default_display_name(),
            register_expires: default_register_expires(),
            register_enabled: true,
        }
    }
}

impl SipConfig {
    pub fn domain_name(&self) -> &str {
        if let Some(ref d) = self.domain {
            d.as_str()
        } else {
            self.registrar
                .split(':')
                .next()
                .unwrap_or(self.registrar.as_str())
        }
    }

    pub fn auth_user(&self) -> &str {
        self.auth_username
            .as_deref()
            .unwrap_or(self.username.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FaxConfig {
    /// Local station identifier (TSI/CSI, max 20 chars per T.30)
    #[serde(default = "default_station_id")]
    pub station_id: String,
    /// UDP port range start for T.38 UDPTL media
    #[serde(default = "default_udptl_port_start")]
    pub udptl_port_start: u16,
    /// UDP port range end for T.38 UDPTL media
    #[serde(default = "default_udptl_port_end")]
    pub udptl_port_end: u16,
    /// UDPTL error-correction redundancy depth (0..=3)
    #[serde(default = "default_udptl_redundancy")]
    pub udptl_redundancy: usize,
    /// Call/fax session timeout in seconds
    #[serde(default = "default_session_timeout")]
    pub session_timeout_secs: u64,
}

impl Default for FaxConfig {
    fn default() -> Self {
        Self {
            station_id: default_station_id(),
            udptl_port_start: default_udptl_port_start(),
            udptl_port_end: default_udptl_port_end(),
            udptl_redundancy: default_udptl_redundancy(),
            session_timeout_secs: default_session_timeout(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebConfig {
    /// HTTP bind address, e.g. "0.0.0.0:8080"
    #[serde(default = "default_web_bind")]
    pub bind_addr: String,
}

impl Default for WebConfig {
    fn default() -> Self {
        Self {
            bind_addr: default_web_bind(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageConfig {
    /// Directory where faxes and metadata index are stored
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            data_dir: default_data_dir(),
        }
    }
}

fn default_sip_bind() -> String {
    "0.0.0.0:5060".to_string()
}
fn default_registrar() -> String {
    "172.18.0.250:5060".to_string()
}
fn default_username() -> String {
    "fax".to_string()
}
fn default_display_name() -> String {
    "Rust Fax".to_string()
}
fn default_register_expires() -> u32 {
    300
}
fn default_true() -> bool {
    true
}
fn default_station_id() -> String {
    "RUST-FAX".to_string()
}
fn default_udptl_port_start() -> u16 {
    40000
}
fn default_udptl_port_end() -> u16 {
    40100
}
fn default_udptl_redundancy() -> usize {
    2
}
fn default_session_timeout() -> u64 {
    120
}
fn default_web_bind() -> String {
    "0.0.0.0:8080".to_string()
}
fn default_data_dir() -> PathBuf {
    PathBuf::from("./data")
}
