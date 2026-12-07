use md5::{Digest, Md5};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SipStartLine {
    Request {
        method: String,
        uri: String,
        version: String,
    },
    Response {
        version: String,
        status: u16,
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct SipMessage {
    pub start_line: SipStartLine,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl SipMessage {
    pub fn new_request(method: impl Into<String>, uri: impl Into<String>) -> Self {
        Self {
            start_line: SipStartLine::Request {
                method: method.into(),
                uri: uri.into(),
                version: "SIP/2.0".to_string(),
            },
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn new_response(status: u16, reason: impl Into<String>) -> Self {
        Self {
            start_line: SipStartLine::Response {
                version: "SIP/2.0".to_string(),
                status,
                reason: reason.into(),
            },
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn is_request(&self) -> bool {
        matches!(self.start_line, SipStartLine::Request { .. })
    }

    pub fn method(&self) -> Option<&str> {
        match &self.start_line {
            SipStartLine::Request { method, .. } => Some(method.as_str()),
            _ => None,
        }
    }

    pub fn request_uri(&self) -> Option<&str> {
        match &self.start_line {
            SipStartLine::Request { uri, .. } => Some(uri.as_str()),
            _ => None,
        }
    }

    pub fn status_code(&self) -> Option<u16> {
        match &self.start_line {
            SipStartLine::Response { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn push_header(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.headers.push((name.into(), value.into()));
    }

    pub fn set_header(&mut self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        let value = value.into();
        let canonical = canonical_header_name(&name);
        self.headers
            .retain(|(k, _)| !canonical_header_name(k).eq_ignore_ascii_case(canonical));
        self.headers.push((name, value));
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let target = canonical_header_name(name);
        self.headers
            .iter()
            .find(|(k, _)| canonical_header_name(k).eq_ignore_ascii_case(target))
            .map(|(_, v)| v.as_str())
    }

    pub fn headers(&self, name: &str) -> Vec<&str> {
        let target = canonical_header_name(name);
        self.headers
            .iter()
            .filter(|(k, _)| canonical_header_name(k).eq_ignore_ascii_case(target))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    pub fn call_id(&self) -> Option<&str> {
        self.header("Call-ID")
    }

    pub fn cseq(&self) -> Option<(u32, &str)> {
        let val = self.header("CSeq")?.trim();
        let mut parts = val.splitn(2, char::is_whitespace);
        let num = parts.next()?.trim().parse::<u32>().ok()?;
        let method = parts.next()?.trim();
        Some((num, method))
    }

    pub fn via_branch(&self) -> Option<String> {
        let via = self.header("Via")?;
        extract_param(via, "branch")
    }

    pub fn set_body(&mut self, content_type: &str, body: Vec<u8>) {
        self.set_header("Content-Type", content_type);
        self.set_header("Content-Length", body.len().to_string());
        self.body = body;
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = String::new();
        match &self.start_line {
            SipStartLine::Request {
                method,
                uri,
                version,
            } => {
                out.push_str(&format!("{method} {uri} {version}\r\n"));
            }
            SipStartLine::Response {
                version,
                status,
                reason,
            } => {
                out.push_str(&format!("{version} {status} {reason}\r\n"));
            }
        }
        let mut has_content_length = false;
        for (k, v) in &self.headers {
            if canonical_header_name(k).eq_ignore_ascii_case("Content-Length") {
                has_content_length = true;
            }
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        if !has_content_length {
            out.push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        }
        out.push_str("\r\n");
        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }

    pub fn parse(raw: &[u8]) -> Result<Self, SipParseError> {
        let sep = find_header_end(raw).ok_or(SipParseError::Incomplete)?;
        let header_str = std::str::from_utf8(&raw[..sep])
            .map_err(|_| SipParseError::Invalid("non-utf8 headers"))?;

        let mut lines = header_str.split("\r\n");
        let first_line = lines
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or(SipParseError::Invalid("empty start line"))?;

        let start_line = if first_line.starts_with("SIP/") {
            let mut parts = first_line.splitn(3, ' ');
            let version = parts
                .next()
                .ok_or(SipParseError::Invalid("missing version"))?
                .to_string();
            let status = parts
                .next()
                .ok_or(SipParseError::Invalid("missing status"))?
                .parse::<u16>()
                .map_err(|_| SipParseError::Invalid("invalid status code"))?;
            let reason = parts.next().unwrap_or("").to_string();
            SipStartLine::Response {
                version,
                status,
                reason,
            }
        } else {
            let mut parts = first_line.splitn(3, ' ');
            let method = parts
                .next()
                .ok_or(SipParseError::Invalid("missing method"))?
                .to_string();
            let uri = parts
                .next()
                .ok_or(SipParseError::Invalid("missing request uri"))?
                .to_string();
            let version = parts
                .next()
                .ok_or(SipParseError::Invalid("missing sip version"))?
                .to_string();
            SipStartLine::Request {
                method,
                uri,
                version,
            }
        };

        let mut headers: Vec<(String, String)> = Vec::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            if line.starts_with(' ') || line.starts_with('\t') {
                if let Some(last) = headers.last_mut() {
                    last.1.push(' ');
                    last.1.push_str(line.trim());
                }
                continue;
            }
            let Some((name, val)) = line.split_once(':') else {
                continue;
            };
            let canonical = canonical_header_name(name.trim()).to_string();
            headers.push((canonical, val.trim().to_string()));
        }

        let body_start = sep + 4;
        let content_len = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Content-Length"))
            .and_then(|(_, v)| v.parse::<usize>().ok())
            .unwrap_or(raw.len().saturating_sub(body_start));

        let body = if raw.len() >= body_start + content_len {
            raw[body_start..body_start + content_len].to_vec()
        } else {
            raw[body_start..].to_vec()
        };

        Ok(Self {
            start_line,
            headers,
            body,
        })
    }
}

impl fmt::Display for SipMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.start_line {
            SipStartLine::Request { method, uri, .. } => write!(f, "{method} {uri}"),
            SipStartLine::Response { status, reason, .. } => write!(f, "{status} {reason}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SipParseError {
    #[error("incomplete sip message")]
    Incomplete,
    #[error("invalid sip message: {0}")]
    Invalid(&'static str),
}

fn find_header_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|w| w == b"\r\n\r\n")
}

pub fn canonical_header_name(name: &str) -> &str {
    match name.to_ascii_lowercase().as_str() {
        "v" | "via" => "Via",
        "f" | "from" => "From",
        "t" | "to" => "To",
        "i" | "call-id" => "Call-ID",
        "m" | "contact" => "Contact",
        "c" | "content-type" => "Content-Type",
        "l" | "content-length" => "Content-Length",
        "cseq" => "CSeq",
        "max-forwards" => "Max-Forwards",
        "expires" => "Expires",
        "user-agent" => "User-Agent",
        "www-authenticate" => "WWW-Authenticate",
        "proxy-authenticate" => "Proxy-Authenticate",
        "authorization" => "Authorization",
        "proxy-authorization" => "Proxy-Authorization",
        "allow" => "Allow",
        "supported" => "Supported",
        _ => name,
    }
}

pub fn extract_param(header_val: &str, param_name: &str) -> Option<String> {
    for part in header_val.split(';').skip(1) {
        let part = part.trim();
        if let Some((k, v)) = part.split_once('=') {
            if k.trim().eq_ignore_ascii_case(param_name) {
                return Some(v.trim().trim_matches('"').to_string());
            }
        }
    }
    None
}

pub fn extract_uri(header_val: &str) -> String {
    if let Some(start) = header_val.find('<') {
        if let Some(end) = header_val[start + 1..].find('>') {
            return header_val[start + 1..start + 1 + end].trim().to_string();
        }
    }
    header_val
        .split(';')
        .next()
        .unwrap_or(header_val)
        .trim()
        .to_string()
}

pub fn append_tag_if_missing(header_val: &str, tag: &str) -> String {
    if extract_param(header_val, "tag").is_some() {
        header_val.to_string()
    } else {
        format!("{header_val};tag={tag}")
    }
}

#[derive(Debug, Clone)]
pub struct DigestChallenge {
    pub realm: String,
    pub nonce: String,
    pub qop: Option<String>,
    pub opaque: Option<String>,
    pub algorithm: String,
}

impl DigestChallenge {
    pub fn parse(header_val: &str) -> Option<Self> {
        let trimmed = header_val.trim();
        let rest = trimmed
            .strip_prefix("Digest ")
            .or_else(|| trimmed.strip_prefix("digest "))?;

        let mut realm = None;
        let mut nonce = None;
        let mut qop = None;
        let mut opaque = None;
        let mut algorithm = "MD5".to_string();

        for part in split_auth_params(rest) {
            if let Some((k, v)) = part.split_once('=') {
                let k = k.trim().to_ascii_lowercase();
                let v = v.trim().trim_matches('"').to_string();
                match k.as_str() {
                    "realm" => realm = Some(v),
                    "nonce" => nonce = Some(v),
                    "qop" => qop = Some(v),
                    "opaque" => opaque = Some(v),
                    "algorithm" => algorithm = v,
                    _ => {}
                }
            }
        }

        Some(Self {
            realm: realm?,
            nonce: nonce?,
            qop,
            opaque,
            algorithm,
        })
    }

    pub fn build_authorization(
        &self,
        username: &str,
        password: &str,
        method: &str,
        uri: &str,
        nc: u32,
        cnonce: &str,
    ) -> String {
        let ha1 = md5_hex(&format!("{username}:{}:{password}", self.realm));
        let ha2 = md5_hex(&format!("{method}:{uri}"));

        let use_auth_qop = self
            .qop
            .as_deref()
            .map(|q| q.split(',').any(|t| t.trim().eq_ignore_ascii_case("auth")))
            .unwrap_or(false);

        let nc_str = format!("{nc:08x}");
        let response = if use_auth_qop {
            md5_hex(&format!("{ha1}:{}:{nc_str}:{cnonce}:auth:{ha2}", self.nonce))
        } else {
            md5_hex(&format!("{ha1}:{}:{ha2}", self.nonce))
        };

        let mut parts = vec![
            format!(r#"username="{username}""#),
            format!(r#"realm="{}""#, self.realm),
            format!(r#"nonce="{}""#, self.nonce),
            format!(r#"uri="{uri}""#),
            format!(r#"response="{response}""#),
            format!("algorithm={}", self.algorithm),
        ];

        if use_auth_qop {
            parts.push("qop=auth".to_string());
            parts.push(format!("nc={nc_str}"));
            parts.push(format!(r#"cnonce="{cnonce}""#));
        }

        if let Some(ref opaque) = self.opaque {
            parts.push(format!(r#"opaque="{opaque}""#));
        }

        format!("Digest {}", parts.join(", "))
    }
}

fn split_auth_params(input: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    for (idx, ch) in input.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ',' if !in_quotes => {
                result.push(input[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < input.len() {
        result.push(input[start..].trim());
    }
    result
}

fn md5_hex(input: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    format!("{digest:x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_sip_request() {
        let mut msg = SipMessage::new_request("INVITE", "sip:1002@127.0.0.1:5060");
        msg.push_header("Via", "SIP/2.0/UDP 127.0.0.1:5061;branch=z9hG4bK123");
        msg.push_header("From", "<sip:1001@127.0.0.1>;tag=abc");
        msg.push_header("To", "<sip:1002@127.0.0.1>");
        msg.push_header("Call-ID", "call-1@127.0.0.1");
        msg.push_header("CSeq", "1 INVITE");
        msg.set_body("application/sdp", b"v=0\r\n".to_vec());

        let bytes = msg.to_bytes();
        let parsed = SipMessage::parse(&bytes).unwrap();
        assert_eq!(parsed.method(), Some("INVITE"));
        assert_eq!(parsed.call_id(), Some("call-1@127.0.0.1"));
        assert_eq!(parsed.cseq(), Some((1, "INVITE")));
        assert_eq!(parsed.via_branch().as_deref(), Some("z9hG4bK123"));
        assert_eq!(parsed.body, b"v=0\r\n");
    }

    #[test]
    fn digest_auth_computation() {
        let challenge = DigestChallenge::parse(
            r#"Digest realm="atlanta.com", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", qop="auth", opaque="5ccc069c403ebaf9f0171e9517f40e41""#,
        )
        .unwrap();
        let auth = challenge.build_authorization(
            "alice",
            "secret",
            "REGISTER",
            "sip:atlanta.com",
            1,
            "0a4f113b",
        );
        assert!(auth.contains("Digest "));
        assert!(auth.contains(r#"realm="atlanta.com""#));
        assert!(auth.contains("qop=auth"));
        assert!(auth.contains("nc=00000001"));
    }
}
