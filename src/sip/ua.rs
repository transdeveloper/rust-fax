use crate::config::{FaxConfig, SipConfig};
use crate::sip::message::{
    DigestChallenge, SipMessage, append_tag_if_missing, extract_param, extract_uri,
};
use crate::sip::sdp::SdpSession;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rand::Rng;
use serde::Serialize;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tokio::net::UdpSocket;
use tokio::sync::{Mutex, RwLock, mpsc, watch};
use tracing::{debug, info, warn};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RegistrationState {
    Disabled,
    Unregistered,
    Registering,
    Registered { expires_at: DateTime<Utc> },
    Failed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SipUaStatus {
    pub local_addr: String,
    pub contact_uri: String,
    pub registrar: String,
    pub username: String,
    pub registration: RegistrationState,
    pub active_calls: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaxMediaMode {
    T38,
    Audio,
}

#[derive(Debug)]
pub struct IncomingCall {
    pub call_id: String,
    pub remote_uri: String,
    pub peer_sip_ip: IpAddr,
    pub media_mode: FaxMediaMode,
    pub mode_rx: watch::Receiver<FaxMediaMode>,
    pub audio_pt: u8,
    pub udptl_socket: Arc<UdpSocket>,
    pub remote_udptl_rx: watch::Receiver<Option<SocketAddr>>,
    pub bye_rx: watch::Receiver<bool>,
    pub sip_ua: Arc<SipUa>,
}

#[derive(Debug)]
pub struct ActiveCall {
    pub call_id: String,
    pub remote_uri: String,
    pub peer_sip_ip: IpAddr,
    pub media_mode: FaxMediaMode,
    pub mode_rx: watch::Receiver<FaxMediaMode>,
    pub audio_pt: u8,
    pub udptl_socket: Arc<UdpSocket>,
    pub remote_udptl: SocketAddr,
    pub remote_udptl_rx: watch::Receiver<Option<SocketAddr>>,
    pub bye_rx: watch::Receiver<bool>,
    sip_ua: Arc<SipUa>,
}

impl ActiveCall {
    pub async fn hangup(&self) {
        if let Err(e) = self.sip_ua.send_bye(&self.call_id).await {
            debug!("BYE for call {} finished with: {e}", self.call_id);
        }
    }
}

#[derive(Debug, Clone)]
struct DialogState {
    call_id: String,
    remote_uri: String,
    local_uri: String,
    local_tag: String,
    remote_tag: Option<String>,
    remote_contact: Option<String>,
    peer_addr: SocketAddr,
    cseq: u32,
    udptl_port: u16,
    sdp_session_id: u64,
    sdp_session_version: u64,
    route_set: Vec<String>,
    bye_tx: watch::Sender<bool>,
    remote_udptl_tx: watch::Sender<Option<SocketAddr>>,
    mode_tx: watch::Sender<FaxMediaMode>,
}

#[derive(Debug)]
pub struct SipUa {
    sip_cfg: SipConfig,
    fax_cfg: FaxConfig,
    socket: Arc<UdpSocket>,
    local_addr: SocketAddr,
    advertised_ip: IpAddr,
    cseq_counter: AtomicU32,
    reg_state: RwLock<RegistrationState>,
    dialogs: Mutex<HashMap<String, DialogState>>,
    pending_txns: Mutex<HashMap<String, mpsc::UnboundedSender<SipMessage>>>,
    incoming_tx: mpsc::UnboundedSender<IncomingCall>,
    reregister_tx: mpsc::UnboundedSender<()>,
    status_tx: watch::Sender<SipUaStatus>,
}

impl SipUa {
    pub async fn start(
        sip_cfg: SipConfig,
        fax_cfg: FaxConfig,
    ) -> anyhow::Result<(Arc<Self>, mpsc::UnboundedReceiver<IncomingCall>)> {
        let socket = Arc::new(UdpSocket::bind(&sip_cfg.bind_addr).await?);
        let local_addr = socket.local_addr()?;

        let advertised_ip: IpAddr = if let Some(ref pub_ip) = sip_cfg.public_ip {
            pub_ip.parse()?
        } else if local_addr.ip().is_unspecified() {
            detect_outbound_ip(&sip_cfg.registrar)
                .await
                .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
        } else {
            local_addr.ip()
        };

        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();
        let (reregister_tx, mut reregister_rx) = mpsc::unbounded_channel();

        let initial_reg = if sip_cfg.register_enabled {
            RegistrationState::Unregistered
        } else {
            RegistrationState::Disabled
        };

        let contact_uri = format!(
            "sip:{}@{}:{}",
            sip_cfg.username,
            advertised_ip,
            local_addr.port()
        );
        let initial_status = SipUaStatus {
            local_addr: local_addr.to_string(),
            contact_uri,
            registrar: sip_cfg.registrar.clone(),
            username: sip_cfg.username.clone(),
            registration: initial_reg.clone(),
            active_calls: 0,
        };
        let (status_tx, _) = watch::channel(initial_status);

        let ua = Arc::new(Self {
            sip_cfg,
            fax_cfg,
            socket,
            local_addr,
            advertised_ip,
            cseq_counter: AtomicU32::new(1),
            reg_state: RwLock::new(initial_reg),
            dialogs: Mutex::new(HashMap::new()),
            pending_txns: Mutex::new(HashMap::new()),
            incoming_tx,
            reregister_tx,
            status_tx,
        });

        // Spawn UDP receive loop
        let ua_recv = Arc::clone(&ua);
        tokio::spawn(async move {
            ua_recv.recv_loop().await;
        });

        // Spawn SIP REGISTER loop
        if ua.sip_cfg.register_enabled {
            let ua_reg = Arc::clone(&ua);
            tokio::spawn(async move {
                ua_reg.register_loop(&mut reregister_rx).await;
            });
        }

        Ok((ua, incoming_rx))
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn advertised_ip(&self) -> IpAddr {
        self.advertised_ip
    }

    pub fn contact_uri(&self) -> String {
        format!(
            "sip:{}@{}:{}",
            self.sip_cfg.username,
            self.advertised_ip,
            self.local_addr.port()
        )
    }

    pub fn aor_uri(&self) -> String {
        format!(
            "sip:{}@{}",
            self.sip_cfg.username,
            self.sip_cfg.domain_name()
        )
    }

    pub async fn status(&self) -> SipUaStatus {
        let registration = self.reg_state.read().await.clone();
        let active_calls = self.dialogs.lock().await.len();
        SipUaStatus {
            local_addr: self.local_addr.to_string(),
            contact_uri: self.contact_uri(),
            registrar: self.sip_cfg.registrar.clone(),
            username: self.sip_cfg.username.clone(),
            registration,
            active_calls,
        }
    }

    pub fn trigger_reregister(&self) {
        let _ = self.reregister_tx.send(());
    }

    pub fn subscribe_status(&self) -> watch::Receiver<SipUaStatus> {
        self.status_tx.subscribe()
    }

    async fn publish_status(&self) {
        let latest = self.status().await;
        self.status_tx.send_if_modified(|cur| {
            if *cur != latest {
                *cur = latest;
                true
            } else {
                false
            }
        });
    }

    pub async fn allocate_udptl_socket(&self) -> anyhow::Result<Arc<UdpSocket>> {
        let bind_ip = self.local_addr.ip();
        for port in self.fax_cfg.udptl_port_start..=self.fax_cfg.udptl_port_end {
            let addr = SocketAddr::new(bind_ip, port);
            if let Ok(sock) = UdpSocket::bind(addr).await {
                return Ok(Arc::new(sock));
            }
        }
        // Fallback to ephemeral port
        let sock = UdpSocket::bind(SocketAddr::new(bind_ip, 0)).await?;
        Ok(Arc::new(sock))
    }

    fn next_cseq(&self) -> u32 {
        self.cseq_counter.fetch_add(1, Ordering::Relaxed)
    }

    fn random_tag() -> String {
        let val: u64 = rand::thread_rng().r#gen();
        format!("{val:016x}")
    }

    fn random_branch() -> String {
        let val: u64 = rand::thread_rng().r#gen();
        format!("z9hG4bK-{val:016x}")
    }

    async fn resolve_registrar(&self) -> anyhow::Result<SocketAddr> {
        let mut addrs = tokio::net::lookup_host(&self.sip_cfg.registrar).await?;
        addrs
            .next()
            .ok_or_else(|| anyhow::anyhow!("cannot resolve registrar {}", self.sip_cfg.registrar))
    }

    async fn register_loop(self: Arc<Self>, reregister_rx: &mut mpsc::UnboundedReceiver<()>) {
        let mut retry_delay_secs = 5u64;
        loop {
            match self.do_register().await {
                Ok(expires) => {
                    retry_delay_secs = 5;
                    let renew_after = ((expires as u64) / 2).max(15);
                    tokio::select! {
                        _ = tokio::time::sleep(std::time::Duration::from_secs(renew_after)) => {}
                        _ = reregister_rx.recv() => {
                            info!("Manual SIP re-registration triggered");
                        }
                    }
                }
                Err(e) => {
                    warn!("SIP REGISTER failed: {e}");
                    *self.reg_state.write().await = RegistrationState::Failed {
                        reason: e.to_string(),
                    };
                    self.publish_status().await;
                    tokio::select! {
                        _ = tokio::time::sleep(std::time::Duration::from_secs(retry_delay_secs)) => {}
                        _ = reregister_rx.recv() => {}
                    }
                    retry_delay_secs = (retry_delay_secs * 2).min(60);
                }
            }
        }
    }

    pub async fn do_register(&self) -> anyhow::Result<u32> {
        *self.reg_state.write().await = RegistrationState::Registering;
        self.publish_status().await;

        let registrar_addr = self.resolve_registrar().await?;
        let registrar_uri = format!("sip:{}", self.sip_cfg.domain_name());
        let aor = self.aor_uri();
        let call_id = format!("reg-{}@{}", Self::random_tag(), self.advertised_ip);
        let from_tag = Self::random_tag();

        let mut cseq = self.next_cseq();
        let mut auth_header: Option<(&'static str, String)> = None;

        for attempt in 0..2 {
            let branch = Self::random_branch();
            let mut req = SipMessage::new_request("REGISTER", &registrar_uri);
            req.push_header(
                "Via",
                format!(
                    "SIP/2.0/UDP {}:{};rport;branch={branch}",
                    self.advertised_ip,
                    self.local_addr.port()
                ),
            );
            req.push_header("Max-Forwards", "70");
            req.push_header(
                "From",
                format!("\"{}\" <{aor}>;tag={from_tag}", self.sip_cfg.display_name),
            );
            req.push_header("To", format!("<{aor}>"));
            req.push_header("Call-ID", &call_id);
            req.push_header("CSeq", format!("{cseq} REGISTER"));
            req.push_header("Contact", format!("<{}>", self.contact_uri()));
            req.push_header("Expires", self.sip_cfg.register_expires.to_string());
            req.push_header("User-Agent", "rust-fax/0.1.0");
            req.push_header("Allow", "INVITE, ACK, CANCEL, BYE, OPTIONS");
            if let Some((hdr_name, ref hdr_val)) = auth_header {
                req.push_header(hdr_name, hdr_val);
            }

            let resp = self
                .send_request_wait(&req, registrar_addr, std::time::Duration::from_secs(5))
                .await?;
            let status = resp.status_code().unwrap_or(0);

            if (200..300).contains(&status) {
                let expires = resp
                    .header("Expires")
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .or_else(|| {
                        resp.header("Contact")
                            .and_then(|c| extract_param(c, "expires"))
                            .and_then(|v| v.parse::<u32>().ok())
                    })
                    .unwrap_or(self.sip_cfg.register_expires);

                let expires_at = Utc::now() + ChronoDuration::seconds(expires as i64);
                *self.reg_state.write().await = RegistrationState::Registered { expires_at };
                self.publish_status().await;
                info!("SIP registered as {aor} (expires in {expires}s)");
                return Ok(expires);
            }

            if (status == 401 || status == 407) && attempt == 0 {
                let (challenge_hdr, auth_hdr_name) = if status == 401 {
                    (resp.header("WWW-Authenticate"), "Authorization")
                } else {
                    (resp.header("Proxy-Authenticate"), "Proxy-Authorization")
                };
                if let Some(raw_challenge) = challenge_hdr {
                    if let Some(challenge) = DigestChallenge::parse(raw_challenge) {
                        let cnonce = Self::random_tag();
                        let auth_val = challenge.build_authorization(
                            self.sip_cfg.auth_user(),
                            &self.sip_cfg.password,
                            "REGISTER",
                            &registrar_uri,
                            1,
                            &cnonce,
                        );
                        auth_header = Some((auth_hdr_name, auth_val));
                        cseq = self.next_cseq();
                        continue;
                    }
                }
            }

            anyhow::bail!("REGISTER rejected with SIP {status}");
        }

        anyhow::bail!("REGISTER failed after authentication retry")
    }

    pub async fn dial(self: &Arc<Self>, target: &str) -> anyhow::Result<ActiveCall> {
        let target_uri = if target.starts_with("sip:") || target.starts_with("sips:") {
            target.to_string()
        } else {
            format!("sip:{}@{}", target.trim(), self.sip_cfg.domain_name())
        };

        // Determine destination socket address: use target host:port if explicit, else registrar
        let peer_addr = self.resolve_target_addr(&target_uri).await?;
        let udptl_socket = self.allocate_udptl_socket().await?;
        let udptl_port = udptl_socket.local_addr()?.port();

        let call_id = format!("fax-{}@{}", Self::random_tag(), self.advertised_ip);
        let from_tag = Self::random_tag();
        let aor = self.aor_uri();
        let session_id: u64 = rand::thread_rng().r#gen();

        // Start with audio SDP (G.711 PCMU/PCMA) so standard SIP PBXs accept the call,
        // then re-INVITE to T.38. If peer rejects audio with 488, fall back to T.38 directly.
        let mut offer_t38_only = false;
        let mut cseq = self.next_cseq();
        let mut auth_header: Option<(&'static str, String)> = None;
        let sdp_version = session_id;

        for attempt in 0..3 {
            let sdp = if offer_t38_only {
                SdpSession::new_t38(self.advertised_ip, udptl_port, session_id, sdp_version)
            } else {
                SdpSession::new_audio(self.advertised_ip, udptl_port, session_id, sdp_version)
            };
            let sdp_bytes = sdp.to_sdp_string().into_bytes();

            let branch = Self::random_branch();
            let mut req = SipMessage::new_request("INVITE", &target_uri);
            req.push_header(
                "Via",
                format!(
                    "SIP/2.0/UDP {}:{};rport;branch={branch}",
                    self.advertised_ip,
                    self.local_addr.port()
                ),
            );
            req.push_header("Max-Forwards", "70");
            req.push_header(
                "From",
                format!("\"{}\" <{aor}>;tag={from_tag}", self.sip_cfg.display_name),
            );
            req.push_header("To", format!("<{target_uri}>"));
            req.push_header("Call-ID", &call_id);
            req.push_header("CSeq", format!("{cseq} INVITE"));
            req.push_header("Contact", format!("<{}>", self.contact_uri()));
            req.push_header("User-Agent", "rust-fax/0.1.0");
            req.push_header("Allow", "INVITE, ACK, CANCEL, BYE, OPTIONS");
            if let Some((hdr_name, ref hdr_val)) = auth_header {
                req.push_header(hdr_name, hdr_val);
            }
            req.set_body("application/sdp", sdp_bytes);

            let txn_key = format!("{call_id}:{cseq}:INVITE");
            let (tx, mut rx) = mpsc::unbounded_channel();
            self.pending_txns.lock().await.insert(txn_key.clone(), tx);

            self.socket.send_to(&req.to_bytes(), peer_addr).await?;
            info!(
                "Sent {} INVITE to {target_uri} via {peer_addr} (Call-ID: {call_id})",
                if offer_t38_only { "T.38" } else { "audio" }
            );

            let final_resp = loop {
                match tokio::time::timeout(std::time::Duration::from_secs(30), rx.recv()).await {
                    Ok(Some(msg)) => {
                        let status = msg.status_code().unwrap_or(0);
                        if (100..200).contains(&status) {
                            info!("INVITE provisional response for {call_id}: SIP {status}");
                            continue;
                        }
                        break msg;
                    }
                    Ok(None) => {
                        self.pending_txns.lock().await.remove(&txn_key);
                        anyhow::bail!("SIP transaction closed");
                    }
                    Err(_) => {
                        self.pending_txns.lock().await.remove(&txn_key);
                        let _ = self.send_cancel(&req, peer_addr).await;
                        anyhow::bail!("INVITE timed out waiting for answer");
                    }
                }
            };
            self.pending_txns.lock().await.remove(&txn_key);

            let status = final_resp.status_code().unwrap_or(0);
            self.send_ack(&req, &final_resp, peer_addr).await?;

            if (200..300).contains(&status) {
                let remote_sdp_str = String::from_utf8_lossy(&final_resp.body);
                let remote_sdp = SdpSession::parse(&remote_sdp_str)
                    .ok_or_else(|| anyhow::anyhow!("200 OK missing valid SDP"))?;

                let remote_tag = final_resp
                    .header("To")
                    .and_then(|v| extract_param(v, "tag"));
                let remote_contact = final_resp.header("Contact").map(extract_uri);
                let mut route_set: Vec<String> = final_resp
                    .headers("Record-Route")
                    .into_iter()
                    .map(|s| s.to_string())
                    .collect();
                route_set.reverse();
                let (bye_tx, bye_rx) = watch::channel(false);

                let mut remote_udptl_opt = remote_sdp
                    .t38_endpoint()
                    .and_then(|(ip, port)| format!("{ip}:{port}").parse::<SocketAddr>().ok());

                let audio_pt = remote_sdp.preferred_audio_pt();
                let (remote_udptl_tx, remote_udptl_rx) = watch::channel(remote_udptl_opt);
                let initial_mode = if remote_udptl_opt.is_some() {
                    FaxMediaMode::T38
                } else {
                    FaxMediaMode::Audio
                };
                let (mode_tx, mode_rx) = watch::channel(initial_mode);
                let mut dialog = DialogState {
                    call_id: call_id.clone(),
                    remote_uri: target_uri.clone(),
                    local_uri: aor.clone(),
                    local_tag: from_tag.clone(),
                    remote_tag,
                    remote_contact,
                    peer_addr,
                    cseq: cseq + 1,
                    udptl_port,
                    sdp_session_id: session_id,
                    sdp_session_version: sdp_version,
                    route_set,
                    bye_tx,
                    remote_udptl_tx,
                    mode_tx,
                };

                self.dialogs.lock().await.insert(call_id.clone(), dialog.clone());
                self.publish_status().await;

                // If the call answered with audio (not T.38 yet), send a T.38 re-INVITE
                let mut media_mode = initial_mode;
                if remote_udptl_opt.is_none() {
                    info!("Call {call_id} answered with audio; sending T.38 re-INVITE");
                    match self.send_t38_reinvite(&mut dialog).await {
                        Ok(t38_addr) => {
                            remote_udptl_opt = Some(t38_addr);
                            media_mode = FaxMediaMode::T38;
                            let _ = dialog.remote_udptl_tx.send(Some(t38_addr));
                            let _ = dialog.mode_tx.send(FaxMediaMode::T38);
                        }
                        Err(e) => {
                            warn!("T.38 re-INVITE failed for {call_id}: {e}; using G.711 audio RTP (PT={audio_pt})");
                            media_mode = FaxMediaMode::Audio;
                            if let Some((ip, port)) = remote_sdp.audio_endpoint() {
                                remote_udptl_opt = format!("{ip}:{port}").parse::<SocketAddr>().ok();
                            }
                        }
                    }
                }

                let remote_udptl = remote_udptl_opt
                    .ok_or_else(|| anyhow::anyhow!("SDP has no T.38 or audio media port"))?;

                return Ok(ActiveCall {
                    call_id,
                    remote_uri: target_uri,
                    peer_sip_ip: peer_addr.ip(),
                    media_mode,
                    mode_rx,
                    audio_pt,
                    udptl_socket,
                    remote_udptl,
                    remote_udptl_rx,
                    bye_rx,
                    sip_ua: Arc::clone(self),
                });
            }

            if status == 488 && !offer_t38_only && attempt < 2 {
                info!("Peer rejected audio INVITE with 488; retrying with T.38 SDP");
                offer_t38_only = true;
                cseq = self.next_cseq();
                continue;
            }

            if (status == 401 || status == 407) && attempt < 2 {
                let (challenge_hdr, auth_hdr_name) = if status == 401 {
                    (final_resp.header("WWW-Authenticate"), "Authorization")
                } else {
                    (
                        final_resp.header("Proxy-Authenticate"),
                        "Proxy-Authorization",
                    )
                };
                if let Some(raw_challenge) = challenge_hdr {
                    if let Some(challenge) = DigestChallenge::parse(raw_challenge) {
                        let cnonce = Self::random_tag();
                        let auth_val = challenge.build_authorization(
                            self.sip_cfg.auth_user(),
                            &self.sip_cfg.password,
                            "INVITE",
                            &target_uri,
                            1,
                            &cnonce,
                        );
                        auth_header = Some((auth_hdr_name, auth_val));
                        cseq = self.next_cseq();
                        continue;
                    }
                }
            }

            anyhow::bail!("Call rejected with SIP {status}");
        }

        anyhow::bail!("Call failed after retries")
    }

    async fn send_t38_reinvite(&self, dialog: &mut DialogState) -> anyhow::Result<SocketAddr> {
        let req_uri = dialog
            .remote_contact
            .clone()
            .unwrap_or_else(|| dialog.remote_uri.clone());
        dialog.sdp_session_version += 1;
        let sdp = SdpSession::new_t38(
            self.advertised_ip,
            dialog.udptl_port,
            dialog.sdp_session_id,
            dialog.sdp_session_version,
        );
        dialog.cseq += 1;
        let cseq = dialog.cseq;

        let mut req = SipMessage::new_request("INVITE", req_uri);
        req.push_header(
            "Via",
            format!(
                "SIP/2.0/UDP {}:{};rport;branch={}",
                self.advertised_ip,
                self.local_addr.port(),
                Self::random_branch()
            ),
        );
        req.push_header("Max-Forwards", "70");
        req.push_header(
            "From",
            format!("<{}>;tag={}", dialog.local_uri, dialog.local_tag),
        );
        let to_val = if let Some(ref rtag) = dialog.remote_tag {
            format!("<{}>;tag={rtag}", dialog.remote_uri)
        } else {
            format!("<{}>", dialog.remote_uri)
        };
        req.push_header("To", to_val);
        req.push_header("Call-ID", &dialog.call_id);
        req.push_header("CSeq", format!("{cseq} INVITE"));
        req.push_header("Contact", format!("<{}>", self.contact_uri()));
        for route in &dialog.route_set {
            req.push_header("Route", route);
        }
        req.set_body("application/sdp", sdp.to_sdp_string().into_bytes());

        let resp = self
            .send_request_wait(&req, dialog.peer_addr, std::time::Duration::from_secs(10))
            .await?;
        let status = resp.status_code().unwrap_or(0);
        self.send_ack(&req, &resp, dialog.peer_addr).await?;

        if !(200..300).contains(&status) {
            anyhow::bail!("T.38 re-INVITE rejected with SIP {status}");
        }

        let sdp_str = String::from_utf8_lossy(&resp.body);
        let parsed = SdpSession::parse(&sdp_str)
            .ok_or_else(|| anyhow::anyhow!("T.38 re-INVITE 200 OK missing SDP"))?;
        let (ip, port) = parsed
            .t38_endpoint()
            .ok_or_else(|| anyhow::anyhow!("T.38 re-INVITE 200 OK missing T.38 media"))?;
        let addr: SocketAddr = format!("{ip}:{port}").parse()?;
        info!("T.38 re-INVITE accepted (remote UDPTL {addr})");
        Ok(addr)
    }

    async fn resolve_target_addr(&self, target_uri: &str) -> anyhow::Result<SocketAddr> {
        let stripped = target_uri
            .strip_prefix("sip:")
            .or_else(|| target_uri.strip_prefix("sips:"))
            .unwrap_or(target_uri);
        let host_part = stripped
            .split('@')
            .nth(1)
            .unwrap_or(stripped)
            .split(';')
            .next()
            .unwrap_or(stripped);

        // If target URI specifies an explicit port, resolve it directly; otherwise route via registrar
        if host_part.contains(':') {
            if let Ok(mut addrs) = tokio::net::lookup_host(host_part).await {
                if let Some(addr) = addrs.next() {
                    return Ok(addr);
                }
            }
        }
        self.resolve_registrar().await
    }

    async fn send_ack(
        &self,
        invite: &SipMessage,
        resp: &SipMessage,
        peer_addr: SocketAddr,
    ) -> anyhow::Result<()> {
        let status = resp.status_code().unwrap_or(200);
        let is_2xx = (200..300).contains(&status);
        // RFC 3261 §17.1.1.3: non-2xx ACK is hop-by-hop (same Request-URI and Via branch);
        // 2xx ACK is end-to-end (Contact Request-URI and new Via branch).
        let req_uri = if is_2xx {
            resp.header("Contact")
                .map(extract_uri)
                .unwrap_or_else(|| invite.request_uri().unwrap_or("").to_string())
        } else {
            invite.request_uri().unwrap_or("").to_string()
        };
        let (cseq_num, _) = invite.cseq().unwrap_or((1, "INVITE"));
        let mut ack = SipMessage::new_request("ACK", req_uri);
        if is_2xx {
            ack.push_header(
                "Via",
                format!(
                    "SIP/2.0/UDP {}:{};rport;branch={}",
                    self.advertised_ip,
                    self.local_addr.port(),
                    Self::random_branch()
                ),
            );
        } else if let Some(via) = invite.header("Via") {
            ack.push_header("Via", via);
        }
        ack.push_header("Max-Forwards", "70");
        if let Some(from) = invite.header("From") {
            ack.push_header("From", from);
        }
        if let Some(to) = resp.header("To").or_else(|| invite.header("To")) {
            ack.push_header("To", to);
        }
        if let Some(cid) = invite.call_id() {
            ack.push_header("Call-ID", cid);
        }
        ack.push_header("CSeq", format!("{cseq_num} ACK"));
        self.socket.send_to(&ack.to_bytes(), peer_addr).await?;
        Ok(())
    }

    async fn send_cancel(&self, invite: &SipMessage, peer_addr: SocketAddr) -> anyhow::Result<()> {
        let (cseq_num, _) = invite.cseq().unwrap_or((1, "INVITE"));
        let mut cancel =
            SipMessage::new_request("CANCEL", invite.request_uri().unwrap_or(""));
        if let Some(via) = invite.header("Via") {
            cancel.push_header("Via", via);
        }
        cancel.push_header("Max-Forwards", "70");
        if let Some(from) = invite.header("From") {
            cancel.push_header("From", from);
        }
        if let Some(to) = invite.header("To") {
            cancel.push_header("To", to);
        }
        if let Some(cid) = invite.call_id() {
            cancel.push_header("Call-ID", cid);
        }
        cancel.push_header("CSeq", format!("{cseq_num} CANCEL"));
        self.socket.send_to(&cancel.to_bytes(), peer_addr).await?;
        Ok(())
    }

    pub async fn send_bye(&self, call_id: &str) -> anyhow::Result<()> {
        let dialog = self.dialogs.lock().await.remove(call_id);
        let Some(mut dialog) = dialog else {
            return Ok(());
        };
        self.publish_status().await;
        let _ = dialog.bye_tx.send(true);

        let target_uri = dialog
            .remote_contact
            .clone()
            .unwrap_or_else(|| dialog.remote_uri.clone());
        let mut bye = SipMessage::new_request("BYE", target_uri);
        bye.push_header(
            "Via",
            format!(
                "SIP/2.0/UDP {}:{};rport;branch={}",
                self.advertised_ip,
                self.local_addr.port(),
                Self::random_branch()
            ),
        );
        bye.push_header("Max-Forwards", "70");
        bye.push_header("From", format!("<{}>;tag={}", dialog.local_uri, dialog.local_tag));
        let to_val = if let Some(ref rtag) = dialog.remote_tag {
            format!("<{}>;tag={rtag}", dialog.remote_uri)
        } else {
            format!("<{}>", dialog.remote_uri)
        };
        bye.push_header("To", to_val);
        bye.push_header("Call-ID", &dialog.call_id);
        dialog.cseq += 1;
        bye.push_header("CSeq", format!("{} BYE", dialog.cseq));
        for route in &dialog.route_set {
            bye.push_header("Route", route);
        }

        let _ = self
            .send_request_wait(&bye, dialog.peer_addr, std::time::Duration::from_secs(2))
            .await;
        Ok(())
    }

    async fn send_request_wait(
        &self,
        req: &SipMessage,
        dest: SocketAddr,
        timeout: std::time::Duration,
    ) -> anyhow::Result<SipMessage> {
        let call_id = req.call_id().unwrap_or("");
        let (cseq_num, method) = req.cseq().unwrap_or((1, ""));
        let key = format!("{call_id}:{cseq_num}:{method}");
        let (tx, mut rx) = mpsc::unbounded_channel();
        self.pending_txns.lock().await.insert(key.clone(), tx);

        self.socket.send_to(&req.to_bytes(), dest).await?;
        let res = tokio::time::timeout(timeout, async {
            while let Some(msg) = rx.recv().await {
                if msg.status_code().unwrap_or(0) >= 200 {
                    return Ok(msg);
                }
            }
            Err(anyhow::anyhow!("transaction channel closed"))
        })
        .await;

        self.pending_txns.lock().await.remove(&key);
        match res {
            Ok(inner) => inner,
            Err(_) => anyhow::bail!("SIP {method} timed out"),
        }
    }

    async fn recv_loop(self: Arc<Self>) {
        let mut buf = vec![0u8; 65535];
        loop {
            match self.socket.recv_from(&mut buf).await {
                Ok((len, src)) => {
                    let data = &buf[..len];
                    // Ignore keepalive CRLF pings
                    if data.iter().all(|b| b.is_ascii_whitespace()) {
                        continue;
                    }
                    match SipMessage::parse(data) {
                        Ok(msg) => {
                            let ua = Arc::clone(&self);
                            tokio::spawn(async move {
                                ua.handle_message(msg, src).await;
                            });
                        }
                        Err(e) => {
                            debug!("Failed to parse SIP packet from {src}: {e}");
                        }
                    }
                }
                Err(e) => {
                    warn!("SIP UDP recv error: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        }
    }

    async fn handle_message(self: Arc<Self>, msg: SipMessage, src: SocketAddr) {
        if msg.is_request() {
            match msg.method().unwrap_or("") {
                "INVITE" => self.handle_invite(msg, src).await,
                "ACK" => {
                    debug!("Received ACK for Call-ID {:?}", msg.call_id());
                }
                "BYE" => self.handle_bye(msg, src).await,
                "CANCEL" => self.handle_cancel(msg, src).await,
                "OPTIONS" => self.handle_options(msg, src).await,
                other => {
                    let resp = Self::build_reply(&msg, 501, "Not Implemented", None);
                    let _ = self.socket.send_to(&resp.to_bytes(), src).await;
                    debug!("Unsupported SIP method {other} from {src}");
                }
            }
        } else {
            let call_id = msg.call_id().unwrap_or("");
            if let Some((cseq_num, method)) = msg.cseq() {
                let key = format!("{call_id}:{cseq_num}:{method}");
                let tx = self.pending_txns.lock().await.get(&key).cloned();
                if let Some(tx) = tx {
                    let _ = tx.send(msg);
                }
            }
        }
    }

    async fn handle_options(&self, req: SipMessage, src: SocketAddr) {
        let mut resp = Self::build_reply(&req, 200, "OK", None);
        resp.push_header("Allow", "INVITE, ACK, CANCEL, BYE, OPTIONS");
        resp.push_header("Accept", "application/sdp");
        let _ = self.socket.send_to(&resp.to_bytes(), src).await;
    }

    async fn handle_cancel(&self, req: SipMessage, src: SocketAddr) {
        let resp = Self::build_reply(&req, 200, "OK", None);
        let _ = self.socket.send_to(&resp.to_bytes(), src).await;
        if let Some(cid) = req.call_id() {
            if let Some(dialog) = self.dialogs.lock().await.remove(cid) {
                let _ = dialog.bye_tx.send(true);
                self.publish_status().await;
            }
        }
    }

    async fn handle_bye(&self, req: SipMessage, src: SocketAddr) {
        let resp = Self::build_reply(&req, 200, "OK", None);
        let _ = self.socket.send_to(&resp.to_bytes(), src).await;
        if let Some(cid) = req.call_id() {
            if let Some(dialog) = self.dialogs.lock().await.remove(cid) {
                info!("Received BYE for call {cid}");
                let _ = dialog.bye_tx.send(true);
                self.publish_status().await;
            }
        }
    }

    async fn handle_invite(self: Arc<Self>, req: SipMessage, src: SocketAddr) {
        let Some(call_id) = req.call_id().map(|s| s.to_string()) else {
            let resp = Self::build_reply(&req, 400, "Bad Request", None);
            let _ = self.socket.send_to(&resp.to_bytes(), src).await;
            return;
        };

        // Check if this is a re-INVITE for an existing dialog (e.g., switching to T.38)
        if let Some(mut existing) = self.dialogs.lock().await.get(&call_id).cloned() {
            existing.sdp_session_version += 1;
            let sdp_str = String::from_utf8_lossy(&req.body);
            let parsed_remote = SdpSession::parse(&sdp_str);
            let is_t38 = parsed_remote
                .as_ref()
                .and_then(|s| s.t38_endpoint())
                .is_some();

            if let Some(t38_addr) = parsed_remote
                .as_ref()
                .and_then(|s| s.t38_endpoint())
                .and_then(|(ip, port)| format!("{ip}:{port}").parse::<SocketAddr>().ok())
            {
                info!("Received T.38 re-INVITE for {call_id} -> remote UDPTL {t38_addr}");
                let _ = existing.remote_udptl_tx.send(Some(t38_addr));
                let _ = existing.mode_tx.send(FaxMediaMode::T38);
            }

            let sdp = if is_t38 {
                SdpSession::new_t38(
                    self.advertised_ip,
                    existing.udptl_port,
                    existing.sdp_session_id,
                    existing.sdp_session_version,
                )
            } else {
                SdpSession::new_audio(
                    self.advertised_ip,
                    existing.udptl_port,
                    existing.sdp_session_id,
                    existing.sdp_session_version,
                )
            };
            self.dialogs.lock().await.insert(call_id, existing.clone());
            let mut ok = Self::build_reply(&req, 200, "OK", Some(&existing.local_tag));
            ok.push_header("Contact", format!("<{}>", self.contact_uri()));
            ok.set_body("application/sdp", sdp.to_sdp_string().into_bytes());
            let _ = self.socket.send_to(&ok.to_bytes(), src).await;
            return;
        }

        // Send 100 Trying
        let trying = Self::build_reply(&req, 100, "Trying", None);
        let _ = self.socket.send_to(&trying.to_bytes(), src).await;

        let local_tag = Self::random_tag();

        // Send 180 Ringing
        let mut ringing = Self::build_reply(&req, 180, "Ringing", Some(&local_tag));
        ringing.push_header("Contact", format!("<{}>", self.contact_uri()));
        let _ = self.socket.send_to(&ringing.to_bytes(), src).await;

        // Allocate UDPTL socket
        let udptl_socket = match self.allocate_udptl_socket().await {
            Ok(s) => s,
            Err(e) => {
                warn!("Failed to allocate UDPTL socket: {e}");
                let err_resp = Self::build_reply(&req, 500, "Server Internal Error", Some(&local_tag));
                let _ = self.socket.send_to(&err_resp.to_bytes(), src).await;
                return;
            }
        };
        let udptl_port = udptl_socket.local_addr().map(|a| a.port()).unwrap_or(40000);

        // Parse remote SDP if present
        let remote_sdp = if !req.body.is_empty() {
            let sdp_str = String::from_utf8_lossy(&req.body);
            SdpSession::parse(&sdp_str)
        } else {
            None
        };
        let remote_t38 = remote_sdp
            .as_ref()
            .and_then(|s| s.t38_endpoint())
            .and_then(|(ip, port)| format!("{ip}:{port}").parse::<SocketAddr>().ok());
        let remote_audio = remote_sdp
            .as_ref()
            .and_then(|s| s.audio_endpoint())
            .and_then(|(ip, port)| format!("{ip}:{port}").parse::<SocketAddr>().ok());
        let media_mode = if remote_t38.is_none() && remote_audio.is_some() {
            FaxMediaMode::Audio
        } else {
            FaxMediaMode::T38
        };

        let remote_uri = req
            .header("From")
            .map(extract_uri)
            .unwrap_or_else(|| format!("sip:{src}"));
        let remote_tag = req.header("From").and_then(|v| extract_param(v, "tag"));
        let remote_contact = req.header("Contact").map(extract_uri);

        let audio_pt = remote_sdp
            .as_ref()
            .map(|s| s.preferred_audio_pt())
            .unwrap_or(0);
        let session_id: u64 = rand::thread_rng().r#gen();
        let (bye_tx, bye_rx) = watch::channel(false);
        let (remote_udptl_tx, remote_udptl_rx) = watch::channel(remote_t38.or(remote_audio));
        let (mode_tx, mode_rx) = watch::channel(media_mode);
        let dialog = DialogState {
            call_id: call_id.clone(),
            remote_uri: remote_uri.clone(),
            local_uri: self.aor_uri(),
            local_tag: local_tag.clone(),
            remote_tag,
            remote_contact,
            peer_addr: src,
            cseq: 1,
            udptl_port,
            sdp_session_id: session_id,
            sdp_session_version: session_id,
            route_set: req
                .headers("Record-Route")
                .into_iter()
                .map(|s| s.to_string())
                .collect(),
            bye_tx,
            remote_udptl_tx,
            mode_tx,
        };
        self.dialogs.lock().await.insert(call_id.clone(), dialog);
        self.publish_status().await;

        // Reply with T.38 SDP if caller offered T.38, otherwise reply with Audio SDP
        // (caller will then re-INVITE to T.38 or hear CED/V.21 audio tones).
        let sdp = if media_mode == FaxMediaMode::Audio {
            SdpSession::new_audio(self.advertised_ip, udptl_port, session_id, session_id)
        } else {
            SdpSession::new_t38(self.advertised_ip, udptl_port, session_id, session_id)
        };
        let mut ok = Self::build_reply(&req, 200, "OK", Some(&local_tag));
        ok.push_header("Contact", format!("<{}>", self.contact_uri()));
        ok.push_header("Allow", "INVITE, ACK, CANCEL, BYE, OPTIONS");
        ok.set_body("application/sdp", sdp.to_sdp_string().into_bytes());
        if let Err(e) = self.socket.send_to(&ok.to_bytes(), src).await {
            warn!("Failed to send 200 OK for {call_id}: {e}");
            self.dialogs.lock().await.remove(&call_id);
            self.publish_status().await;
            return;
        }

        info!(
            "Answered inbound fax call {call_id} from {remote_uri} ({media_mode:?} port {udptl_port})"
        );
        let _ = self.incoming_tx.send(IncomingCall {
            call_id,
            remote_uri,
            peer_sip_ip: src.ip(),
            media_mode,
            mode_rx,
            audio_pt,
            udptl_socket,
            remote_udptl_rx,
            bye_rx,
            sip_ua: Arc::clone(&self),
        });
    }

    fn build_reply(
        req: &SipMessage,
        status: u16,
        reason: &str,
        to_tag: Option<&str>,
    ) -> SipMessage {
        let mut resp = SipMessage::new_response(status, reason);
        for via in req.headers("Via") {
            resp.push_header("Via", via);
        }
        if let Some(from) = req.header("From") {
            resp.push_header("From", from);
        }
        if let Some(to) = req.header("To") {
            let to_val = if let Some(tag) = to_tag {
                append_tag_if_missing(to, tag)
            } else {
                to.to_string()
            };
            resp.push_header("To", to_val);
        }
        if let Some(cid) = req.call_id() {
            resp.push_header("Call-ID", cid);
        }
        if let Some(cseq) = req.header("CSeq") {
            resp.push_header("CSeq", cseq);
        }
        resp.push_header("User-Agent", "rust-fax/0.1.0");
        resp
    }
}

async fn detect_outbound_ip(target: &str) -> Option<IpAddr> {
    let mut addrs = tokio::net::lookup_host(target).await.ok()?;
    let dest = addrs.next()?;
    let sock = UdpSocket::bind("0.0.0.0:0").await.ok()?;
    sock.connect(dest).await.ok()?;
    sock.local_addr().ok().map(|a| a.ip())
}
