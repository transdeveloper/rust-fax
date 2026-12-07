use std::net::IpAddr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaKind {
    T38Image,
    Audio,
    Other(String),
}

#[derive(Debug, Clone)]
pub struct SdpMedia {
    pub kind: MediaKind,
    pub port: u16,
    pub proto: String,
    pub formats: Vec<String>,
    pub attributes: Vec<(String, Option<String>)>,
}

#[derive(Debug, Clone)]
pub struct SdpSession {
    pub origin_user: String,
    pub session_id: u64,
    pub session_version: u64,
    pub connection_ip: String,
    pub session_name: String,
    pub media: Vec<SdpMedia>,
}

impl SdpSession {
    pub fn new_audio(local_ip: IpAddr, rtp_port: u16, session_id: u64, session_version: u64) -> Self {
        let ip_str = local_ip.to_string();
        Self {
            origin_user: "rust-fax".to_string(),
            session_id,
            session_version,
            connection_ip: ip_str,
            session_name: "Rust Fax".to_string(),
            media: vec![SdpMedia {
                kind: MediaKind::Audio,
                port: rtp_port,
                proto: "RTP/AVP".to_string(),
                formats: vec!["0".to_string(), "8".to_string(), "101".to_string()],
                attributes: vec![
                    ("rtpmap".to_string(), Some("0 PCMU/8000".to_string())),
                    ("rtpmap".to_string(), Some("8 PCMA/8000".to_string())),
                    ("rtpmap".to_string(), Some("101 telephone-event/8000".to_string())),
                    ("fmtp".to_string(), Some("101 0-16".to_string())),
                    ("ptime".to_string(), Some("20".to_string())),
                    ("sendrecv".to_string(), None),
                ],
            }],
        }
    }

    pub fn new_t38(local_ip: IpAddr, udptl_port: u16, session_id: u64, session_version: u64) -> Self {
        let ip_str = local_ip.to_string();
        Self {
            origin_user: "rust-fax".to_string(),
            session_id,
            session_version,
            connection_ip: ip_str,
            session_name: "Rust Fax T.38".to_string(),
            media: vec![SdpMedia {
                kind: MediaKind::T38Image,
                port: udptl_port,
                proto: "udptl".to_string(),
                formats: vec!["t38".to_string()],
                attributes: vec![
                    ("T38FaxVersion".to_string(), Some("3".to_string())),
                    ("T38MaxBitRate".to_string(), Some("33600".to_string())),
                    ("T38FaxFillBitRemoval".to_string(), None),
                    ("T38FaxTranscodingMMR".to_string(), None),
                    ("T38FaxTranscodingJBIG".to_string(), None),
                    (
                        "T38FaxRateManagement".to_string(),
                        Some("transferredTCF".to_string()),
                    ),
                    ("T38FaxMaxBuffer".to_string(), Some("262".to_string())),
                    ("T38FaxMaxDatagram".to_string(), Some("176".to_string())),
                    (
                        "T38FaxUdpEC".to_string(),
                        Some("t38UDPRedundancy".to_string()),
                    ),
                ],
            }],
        }
    }

    pub fn to_sdp_string(&self) -> String {
        let addr_type = if self.connection_ip.contains(':') {
            "IP6"
        } else {
            "IP4"
        };
        let mut s = String::new();
        s.push_str("v=0\r\n");
        s.push_str(&format!(
            "o={} {} {} IN {} {}\r\n",
            self.origin_user, self.session_id, self.session_version, addr_type, self.connection_ip
        ));
        s.push_str(&format!("s={}\r\n", self.session_name));
        s.push_str(&format!("c=IN {} {}\r\n", addr_type, self.connection_ip));
        s.push_str("t=0 0\r\n");

        for m in &self.media {
            let kind_str = match &m.kind {
                MediaKind::T38Image => "image",
                MediaKind::Audio => "audio",
                MediaKind::Other(other) => other.as_str(),
            };
            s.push_str(&format!(
                "m={} {} {} {}\r\n",
                kind_str,
                m.port,
                m.proto,
                m.formats.join(" ")
            ));
            for (k, v) in &m.attributes {
                if let Some(val) = v {
                    s.push_str(&format!("a={k}:{val}\r\n"));
                } else {
                    s.push_str(&format!("a={k}\r\n"));
                }
            }
        }
        s
    }

    pub fn parse(raw: &str) -> Option<Self> {
        let mut origin_user = "-".to_string();
        let mut session_id = 0u64;
        let mut session_version = 0u64;
        let mut connection_ip = String::new();
        let mut session_name = "-".to_string();
        let mut media: Vec<SdpMedia> = Vec::new();

        for line in raw.lines() {
            let line = line.trim();
            if line.len() < 2 || !line.as_bytes()[1].eq(&b'=') {
                continue;
            }
            let key = line.as_bytes()[0] as char;
            let val = &line[2..];
            match key {
                'o' => {
                    let parts: Vec<&str> = val.split_whitespace().collect();
                    if parts.len() >= 6 {
                        origin_user = parts[0].to_string();
                        session_id = parts[1].parse().unwrap_or(0);
                        session_version = parts[2].parse().unwrap_or(0);
                        if connection_ip.is_empty() {
                            connection_ip = parts[5].to_string();
                        }
                    }
                }
                's' => {
                    session_name = val.to_string();
                }
                'c' => {
                    let parts: Vec<&str> = val.split_whitespace().collect();
                    if parts.len() >= 3 {
                        connection_ip = parts[2].split('/').next().unwrap_or(parts[2]).to_string();
                    }
                }
                'm' => {
                    let parts: Vec<&str> = val.split_whitespace().collect();
                    if parts.len() >= 4 {
                        let kind = match parts[0] {
                            "image" => MediaKind::T38Image,
                            "audio" => MediaKind::Audio,
                            other => MediaKind::Other(other.to_string()),
                        };
                        let port = parts[1].parse::<u16>().unwrap_or(0);
                        let proto = parts[2].to_string();
                        let formats = parts[3..].iter().map(|s| s.to_string()).collect();
                        media.push(SdpMedia {
                            kind,
                            port,
                            proto,
                            formats,
                            attributes: Vec::new(),
                        });
                    }
                }
                'a' => {
                    if let Some(last) = media.last_mut() {
                        if let Some((k, v)) = val.split_once(':') {
                            last.attributes
                                .push((k.trim().to_string(), Some(v.trim().to_string())));
                        } else {
                            last.attributes.push((val.trim().to_string(), None));
                        }
                    }
                }
                _ => {}
            }
        }

        if connection_ip.is_empty() || media.is_empty() {
            return None;
        }

        Some(Self {
            origin_user,
            session_id,
            session_version,
            connection_ip,
            session_name,
            media,
        })
    }

    pub fn t38_endpoint(&self) -> Option<(String, u16)> {
        self.media
            .iter()
            .find(|m| m.kind == MediaKind::T38Image && m.port > 0)
            .map(|m| (self.connection_ip.clone(), m.port))
    }

    pub fn audio_endpoint(&self) -> Option<(String, u16)> {
        self.media
            .iter()
            .find(|m| m.kind == MediaKind::Audio && m.port > 0)
            .map(|m| (self.connection_ip.clone(), m.port))
    }

    /// Return negotiated audio payload type (0 = PCMU, 8 = PCMA).
    pub fn preferred_audio_pt(&self) -> u8 {
        if let Some(m) = self.media.iter().find(|m| m.kind == MediaKind::Audio) {
            if m.formats.iter().any(|f| f == "0") {
                return 0;
            }
            if m.formats.iter().any(|f| f == "8") {
                return 8;
            }
        }
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn roundtrip_t38_sdp() {
        let sdp = SdpSession::new_t38(IpAddr::V4(Ipv4Addr::LOCALHOST), 40000, 12345, 12345);
        let text = sdp.to_sdp_string();
        let parsed = SdpSession::parse(&text).unwrap();
        assert_eq!(
            parsed.t38_endpoint(),
            Some(("127.0.0.1".to_string(), 40000))
        );
    }
}
