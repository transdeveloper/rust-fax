use crate::fax::{FaxPage, ProgressTx};
use crate::fax::t30::{HdlcFrame, ReceivedFax, SendFaxResult, fcf};
use crate::fax::t4::{decode_t4_1d, encode_t4_1d};
use crate::fax::v21::{V21Demodulator, modulate_v21_hdlc};
use crate::fax::v27::{demodulate_v27_2400, modulate_v27_2400_long};
use crate::sip::FaxMediaMode;
use rand::Rng;

pub enum AudioReceiveOutcome {
    Received(ReceivedFax),
    SwitchedToT38,
}

pub enum AudioSendOutcome {
    Sent(SendFaxResult),
    SwitchedToT38,
}
use std::f64::consts::PI;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tracing::info;

const SAMPLE_RATE: f64 = 8000.0;
const SAMPLES_PER_PACKET: usize = 160; // 20ms @ 8kHz

/// Encode a 16-bit linear PCM sample into 8-bit G.711 u-law (PCMU).
pub fn ulaw_encode(sample: i16) -> u8 {
    const BIAS: i32 = 0x84;
    const CLIP: i32 = 32635;

    let mut s = sample as i32;
    let sign = if s < 0 {
        s = -s;
        0x80
    } else {
        0x00
    };
    if s > CLIP {
        s = CLIP;
    }
    s += BIAS;

    let mut exp = 7u8;
    let mut mask = 0x4000;
    while (s & mask) == 0 && exp > 0 {
        exp -= 1;
        mask >>= 1;
    }
    let mantissa = ((s >> (exp + 3)) & 0x0F) as u8;
    !(sign | (exp << 4) | mantissa)
}

/// Decode an 8-bit G.711 u-law (PCMU) sample into 16-bit linear PCM.
pub fn ulaw_decode(u: u8) -> i16 {
    let u = !u;
    let sign = (u & 0x80) != 0;
    let exp = ((u >> 4) & 0x07) as i32;
    let mantissa = (u & 0x0F) as i32;
    let mut sample = ((mantissa << 3) + 0x84) << exp;
    sample -= 0x84;
    if sign {
        -(sample as i16)
    } else {
        sample as i16
    }
}

/// Encode a 16-bit linear PCM sample into 8-bit G.711 A-law (PCMA).
pub fn alaw_encode(sample: i16) -> u8 {
    let mut pcm = (sample >> 3) as i32;
    let sign = if pcm < 0 {
        pcm = -pcm - 1;
        0x00
    } else {
        0x80
    };
    let mut seg = 7i32;
    for s in 0..7 {
        if pcm < (0x20 << s) {
            seg = s;
            break;
        }
    }
    let mantissa = if seg == 0 {
        (pcm >> 1) & 0x0F
    } else {
        (pcm >> seg) & 0x0F
    };
    ((sign | (seg << 4) | mantissa) as u8) ^ 0x55
}

/// Decode an 8-bit G.711 A-law (PCMA) sample into 16-bit linear PCM.
pub fn alaw_decode(a: u8) -> i16 {
    let a = a ^ 0x55;
    let sign = (a & 0x80) != 0;
    let seg = ((a & 0x70) >> 4) as i32;
    let mut val = ((a & 0x0F) as i32) << 4;
    if seg > 0 {
        val = (val + 0x108) << (seg - 1);
    } else {
        val += 8;
    }
    if sign {
        val as i16
    } else {
        -(val as i16)
    }
}

fn encode_g711(pt: u8, sample: i16) -> u8 {
    if pt == 8 {
        alaw_encode(sample)
    } else {
        ulaw_encode(sample)
    }
}

fn decode_g711(pt: u8, byte: u8) -> i16 {
    if pt == 8 {
        alaw_decode(byte)
    } else {
        ulaw_decode(byte)
    }
}

struct RtpFaxTransport {
    socket: Arc<UdpSocket>,
    remote: SocketAddr,
    /// Hairpin-NAT fallback: if SDP advertised a public IP (e.g. externip) while SIP came
    /// from a local/VPN peer IP, send initial packets to both until the first RTP packet arrives.
    fallback_remote: Option<SocketAddr>,
    payload_type: u8,
    seq: u16,
    timestamp: u32,
    ssrc: u32,
    first_packet: bool,
    logged_rx: bool,
    v21: V21Demodulator,
}

struct SendProgress<'a> {
    tx: &'a ProgressTx,
    start_pct: u8,
    end_pct: u8,
    label: String,
    remaining_pages: usize,
}

impl RtpFaxTransport {
    fn new(
        socket: Arc<UdpSocket>,
        remote: SocketAddr,
        peer_sip_ip: IpAddr,
        payload_type: u8,
    ) -> Self {
        let mut rng = rand::thread_rng();
        let fallback_remote = if remote.ip() != peer_sip_ip {
            Some(SocketAddr::new(peer_sip_ip, remote.port()))
        } else {
            None
        };
        Self {
            socket,
            remote,
            fallback_remote,
            payload_type,
            seq: rng.r#gen(),
            timestamp: rng.r#gen(),
            ssrc: rng.r#gen(),
            first_packet: true,
            logged_rx: false,
            v21: V21Demodulator::new(),
        }
    }

    async fn send_pcm_chunk(&mut self, pcm: &[i16]) -> anyhow::Result<()> {
        let mut pkt = Vec::with_capacity(12 + pcm.len());
        pkt.push(0x80);
        let marker = if self.first_packet {
            self.first_packet = false;
            0x80
        } else {
            0x00
        };
        pkt.push(marker | (self.payload_type & 0x7F));
        pkt.extend_from_slice(&self.seq.to_be_bytes());
        pkt.extend_from_slice(&self.timestamp.to_be_bytes());
        pkt.extend_from_slice(&self.ssrc.to_be_bytes());
        for &s in pcm {
            pkt.push(encode_g711(self.payload_type, s));
        }
        self.seq = self.seq.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(pcm.len() as u32);
        self.socket.send_to(&pkt, self.remote).await?;
        if !self.logged_rx {
            if let Some(fb) = self.fallback_remote {
                let _ = self.socket.send_to(&pkt, fb).await;
            }
        }
        Ok(())
    }

    fn drain_incoming_pcm(&mut self, out_pcm: &mut Vec<i16>) {
        let mut buf = [0u8; 2048];
        while let Ok((len, src)) = self.socket.try_recv_from(&mut buf) {
            if !self.logged_rx {
                info!("Receiving RTP audio from {src}");
                self.logged_rx = true;
            }
            if src != self.remote {
                self.remote = src;
            }
            if len > 12 && (buf[0] & 0xC0) == 0x80 {
                let pt = buf[1] & 0x7F;
                let cc = (buf[0] & 0x0F) as usize;
                let hdr_len = 12 + cc * 4;
                if len > hdr_len && (pt == 0 || pt == 8) {
                    for &b in &buf[hdr_len..len] {
                        out_pcm.push(decode_g711(pt, b));
                    }
                }
            }
        }
    }

    async fn play_samples_collecting(
        &mut self,
        samples: &[i16],
        bye_rx: &watch::Receiver<bool>,
    ) -> anyhow::Result<Vec<HdlcFrame>> {
        self.play_samples_with_progress(samples, bye_rx, None).await
    }

    async fn play_samples_with_progress(
        &mut self,
        samples: &[i16],
        bye_rx: &watch::Receiver<bool>,
        progress_range: Option<SendProgress<'_>>,
    ) -> anyhow::Result<Vec<HdlcFrame>> {
        let mut ticker = tokio::time::interval(Duration::from_millis(20));
        let mut frames = Vec::new();
        let mut rx_pcm = Vec::new();
        let total_chunks = samples.len().div_ceil(SAMPLES_PER_PACKET).max(1);
        let mut last_pct = 255u8;
        let mut last_eta: Option<u64> = None;
        let mut rx_samples_total = 0usize;
        let mut rx_peak_abs = 0i32;

        for (cidx, chunk) in samples.chunks(SAMPLES_PER_PACKET).enumerate() {
            if *bye_rx.borrow() {
                break;
            }
            self.drain_incoming_pcm(&mut rx_pcm);
            if !rx_pcm.is_empty() {
                rx_samples_total += rx_pcm.len();
                for &s in &rx_pcm {
                    let a = (s as i32).abs();
                    if a > rx_peak_abs {
                        rx_peak_abs = a;
                    }
                }
                frames.extend(self.v21.push_samples(&rx_pcm));
                rx_pcm.clear();
            }
            ticker.tick().await;
            if chunk.len() == SAMPLES_PER_PACKET {
                self.send_pcm_chunk(chunk).await?;
            } else {
                let mut padded = [0i16; SAMPLES_PER_PACKET];
                padded[..chunk.len()].copy_from_slice(chunk);
                self.send_pcm_chunk(&padded).await?;
            }
            if let Some(ref sp) = progress_range {
                let span = sp.end_pct.saturating_sub(sp.start_pct) as usize;
                let pct = sp.start_pct + (((cidx + 1) * span) / total_chunks) as u8;
                let rem_chunks = total_chunks.saturating_sub(cidx + 1);
                let cur_rem_ms = (rem_chunks as u64) * 20;
                let extra_ms = (sp.remaining_pages as u64) * (total_chunks as u64) * 20;
                let eta_secs = (cur_rem_ms + extra_ms).div_ceil(1000);
                if pct != last_pct || last_eta != Some(eta_secs) {
                    last_pct = pct;
                    last_eta = Some(eta_secs);
                    sp.tx
                        .report_with_eta(pct, sp.label.clone(), Some(eta_secs));
                }
            }
        }
        info!(
            "RTP tx burst done ({} ms -> {}, rx_samples={}, rx_peak_pcm={}, rx_v21_frames={})",
            (samples.len() * 1000) / 8000,
            self.remote,
            rx_samples_total,
            rx_peak_abs,
            frames.len()
        );
        Ok(frames)
    }

    async fn wait_for_hdlc(
        &mut self,
        timeout: Duration,
        bye_rx: &watch::Receiver<bool>,
    ) -> anyhow::Result<Vec<HdlcFrame>> {
        let mut buf = [0u8; 2048];
        let mut rx_pcm = Vec::new();
        let deadline = tokio::time::Instant::now() + timeout;
        let silence = [0i16; SAMPLES_PER_PACKET];
        let mut ticker = tokio::time::interval(Duration::from_millis(20));

        let mut pkts = 0usize;
        let mut peak_abs = 0i32;

        while tokio::time::Instant::now() < deadline {
            if *bye_rx.borrow() {
                break;
            }
            ticker.tick().await;
            let _ = self.send_pcm_chunk(&silence).await;

            while let Ok((len, src)) = self.socket.try_recv_from(&mut buf) {
                if !self.logged_rx {
                    info!("Receiving RTP audio from {src}");
                    self.logged_rx = true;
                }
                if src != self.remote {
                    self.remote = src;
                }
                if len > 12 && (buf[0] & 0xC0) == 0x80 {
                    let pt = buf[1] & 0x7F;
                    let cc = (buf[0] & 0x0F) as usize;
                    let hdr_len = 12 + cc * 4;
                    if len > hdr_len && (pt == 0 || pt == 8) {
                        pkts += 1;
                        rx_pcm.clear();
                        for &b in &buf[hdr_len..len] {
                            let s = decode_g711(pt, b);
                            let a = (s as i32).abs();
                            if a > peak_abs {
                                peak_abs = a;
                            }
                            rx_pcm.push(s);
                        }
                        let frames = self.v21.push_samples(&rx_pcm);
                        if !frames.is_empty() {
                            return Ok(frames);
                        }
                    }
                }
            }
        }
        info!("wait_for_hdlc ended with 0 frames (rx_pkts={pkts}, peak_pcm={peak_abs})");
        Ok(Vec::new())
    }
}

fn append_tone(out: &mut Vec<i16>, freq_hz: f64, duration_ms: usize, amplitude: f64) {
    let count = (SAMPLE_RATE * (duration_ms as f64 / 1000.0)) as usize;
    for i in 0..count {
        let t = (i as f64) / SAMPLE_RATE;
        let val = (2.0 * PI * freq_hz * t).sin() * amplitude;
        out.push(val as i16);
    }
}

fn append_silence(out: &mut Vec<i16>, duration_ms: usize) {
    let count = (SAMPLE_RATE * (duration_ms as f64 / 1000.0)) as usize;
    out.resize(out.len() + count, 0);
}

/// Receive a T.30/T.4 fax over G.711 PCMU/PCMA RTP audio (CED + V.21 300bps + V.27ter 2400bps).
/// Returns `AudioReceiveOutcome::SwitchedToT38` if the remote ATA/gateway sends a T.38 re-INVITE mid-call.
pub async fn receive_fax_audio(
    socket: Arc<UdpSocket>,
    mut remote_addr_rx: watch::Receiver<Option<SocketAddr>>,
    peer_sip_ip: IpAddr,
    mode_rx: watch::Receiver<FaxMediaMode>,
    audio_pt: u8,
    station_id: &str,
    timeout: Duration,
    bye_rx: watch::Receiver<bool>,
    progress: ProgressTx,
) -> anyhow::Result<AudioReceiveOutcome> {
    let deadline = tokio::time::Instant::now() + timeout;

    let mut remote = *remote_addr_rx.borrow();
    if remote.is_none() {
        let mut buf = [0u8; 2048];
        if let Ok(Ok((_, src))) =
            tokio::time::timeout(Duration::from_secs(2), socket.recv_from(&mut buf)).await
        {
            remote = Some(src);
        } else {
            remote = *remote_addr_rx.borrow_and_update();
        }
    }
    let Some(remote_addr) = remote else {
        anyhow::bail!("no remote RTP endpoint for inbound audio fax");
    };

    let mut rtp = RtpFaxTransport::new(socket, remote_addr, peer_sip_ip, audio_pt);

    // 1. Play 200ms silence + 3000ms CED (2100 Hz) answer tone
    let mut intro = Vec::new();
    append_silence(&mut intro, 200);
    append_tone(&mut intro, 2100.0, 3000, 11000.0);
    append_silence(&mut intro, 75);
    info!("Playing CED 2100 Hz fax answer tone to {remote_addr}");
    progress.report(10, "answering (CED)");
    rtp.play_samples_collecting(&intro, &bye_rx).await?;
    if *mode_rx.borrow() == FaxMediaMode::T38 {
        return Ok(AudioReceiveOutcome::SwitchedToT38);
    }

    // 2. Send CSI + DIS (advertising Group 3 + V.27ter/V.29/V.17) until DCS arrives
    progress.report(18, "negotiating (DIS)");
    let csi = HdlcFrame::station_id(fcf::CSI, station_id);
    let dis = HdlcFrame::new(fcf::DIS, true, vec![0x00, 0xEE, 0xF8]);
    let mut dis_audio = modulate_v21_hdlc(&[csi, dis]);
    append_silence(&mut dis_audio, 1000);

    let mut remote_station_id: Option<String> = None;
    loop {
        if *mode_rx.borrow() == FaxMediaMode::T38 {
            return Ok(AudioReceiveOutcome::SwitchedToT38);
        }
        if *bye_rx.borrow() {
            anyhow::bail!("call ended by remote before DCS received");
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("audio fax receive timed out waiting for DCS");
        }
        let mut frames = rtp.play_samples_collecting(&dis_audio, &bye_rx).await?;
        if *mode_rx.borrow() == FaxMediaMode::T38 {
            return Ok(AudioReceiveOutcome::SwitchedToT38);
        }
        if frames.is_empty() {
            frames = rtp.wait_for_hdlc(Duration::from_millis(600), &bye_rx).await?;
        }
        let mut got_dcs = false;
        for f in frames {
            match fcf::base(f.fcf) {
                fcf::TSI => {
                    let id = f.parse_station_id();
                    if !id.is_empty() {
                        remote_station_id = Some(id);
                    }
                }
                fcf::DCS => got_dcs = true,
                fcf::DCN => anyhow::bail!("remote sent DCN"),
                _ => {}
            }
        }
        if got_dcs {
            break;
        }
    }

    // 2b. Wait for incoming TCF burst to finish before sending CFR (per ITU-T T.30)
    progress.report(28, "training (TCF)");
    {
        let tcf_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        let silence_pkt = [0i16; SAMPLES_PER_PACKET];
        let mut ticker = tokio::time::interval(Duration::from_millis(20));
        let mut buf = [0u8; 2048];
        let mut saw_tcf = false;
        let mut quiet_pkts = 0usize;
        while tokio::time::Instant::now() < tcf_deadline && !*bye_rx.borrow() {
            ticker.tick().await;
            let _ = rtp.send_pcm_chunk(&silence_pkt).await;
            while let Ok((len, src)) = rtp.socket.try_recv_from(&mut buf) {
                if src != rtp.remote {
                    rtp.remote = src;
                }
                if len > 12 && (buf[0] & 0xC0) == 0x80 {
                    let pt = buf[1] & 0x7F;
                    let cc = (buf[0] & 0x0F) as usize;
                    let hdr_len = 12 + cc * 4;
                    if len > hdr_len && (pt == 0 || pt == 8) {
                        let mut energy = 0.0_f64;
                        let count = (len - hdr_len).max(1) as f64;
                        for &b in &buf[hdr_len..len] {
                            let s = decode_g711(pt, b) as f64;
                            energy += s * s;
                        }
                        if (energy / count).sqrt() > 500.0 {
                            saw_tcf = true;
                            quiet_pkts = 0;
                        } else if saw_tcf {
                            quiet_pkts += 1;
                        }
                    }
                }
            }
            if saw_tcf && quiet_pkts >= 6 {
                break;
            }
        }
    }

    // 3. Send CFR
    let cfr_audio = modulate_v21_hdlc(&[HdlcFrame::new(fcf::CFR, true, Vec::new())]);
    rtp.play_samples_collecting(&cfr_audio, &bye_rx).await?;
    info!("Audio fax receiver sent CFR");
    progress.report(38, "receiving page 1");

    // 4. Receive V.27ter 2400bps pages + MPS/EOP
    let mut pages = Vec::new();
    let mut silence_pkt = Vec::with_capacity(SAMPLES_PER_PACKET);
    silence_pkt.resize(SAMPLES_PER_PACKET, 0i16);

    loop {
        let mut page_pcm: Vec<i16> = Vec::new();
        let mut silent_runs = 0usize;
        let mut saw_energy = false;
        let mut post_msg: Option<u8> = None;
        let mut buf = [0u8; 2048];
        let mut ticker = tokio::time::interval(Duration::from_millis(20));
        let cur_page_num = pages.len() + 1;
        let mut last_rx_pct = 0u8;

        while tokio::time::Instant::now() < deadline {
            if *bye_rx.borrow() {
                break;
            }
            ticker.tick().await;
            let _ = rtp.send_pcm_chunk(&silence_pkt).await;

            while let Ok((len, src)) = rtp.socket.try_recv_from(&mut buf) {
                if src != rtp.remote {
                    rtp.remote = src;
                }
                if len > 12 && (buf[0] & 0xC0) == 0x80 {
                    let pt = buf[1] & 0x7F;
                    let cc = (buf[0] & 0x0F) as usize;
                    let hdr_len = 12 + cc * 4;
                    if len > hdr_len && (pt == 0 || pt == 8) {
                        let mut chunk_pcm = Vec::with_capacity(len - hdr_len);
                        let mut energy = 0.0_f64;
                        for &b in &buf[hdr_len..len] {
                            let s = decode_g711(pt, b);
                            energy += (s as f64) * (s as f64);
                            chunk_pcm.push(s);
                        }
                        let rms = (energy / chunk_pcm.len().max(1) as f64).sqrt();
                        if rms > 500.0 {
                            saw_energy = true;
                            silent_runs = 0;
                        } else if saw_energy {
                            silent_runs += 1;
                        }
                        page_pcm.extend_from_slice(&chunk_pcm);
                        let est = (40 + (page_pcm.len() / 2400).min(50)) as u8;
                        if est != last_rx_pct {
                            last_rx_pct = est;
                            progress.report(est, format!("receiving page {cur_page_num}"));
                        }
                        for f in rtp.v21.push_samples(&chunk_pcm) {
                            let base = fcf::base(f.fcf);
                            if matches!(base, fcf::MPS | fcf::EOP | fcf::EOM | fcf::DCN) {
                                post_msg = Some(base);
                            }
                        }
                    }
                }
            }
            if post_msg.is_some() || (saw_energy && silent_runs >= 25) {
                break;
            }
        }

        if !page_pcm.is_empty() {
            let t4 = demodulate_v27_2400(&page_pcm);
            if !t4.is_empty() {
                let page = decode_t4_1d(&t4);
                info!(
                    "Decoded audio fax page {} ({}x{})",
                    pages.len() + 1,
                    page.width,
                    page.height
                );
                pages.push(page);
            }
        }

        if post_msg.is_none() {
            for f in rtp.wait_for_hdlc(Duration::from_secs(4), &bye_rx).await? {
                let base = fcf::base(f.fcf);
                if matches!(base, fcf::MPS | fcf::EOP | fcf::EOM | fcf::DCN) {
                    post_msg = Some(base);
                }
            }
        }

        match post_msg {
            Some(fcf::MPS) | Some(fcf::EOM) => {
                let mcf = modulate_v21_hdlc(&[HdlcFrame::new(fcf::MCF, true, Vec::new())]);
                rtp.play_samples_collecting(&mcf, &bye_rx).await?;
            }
            Some(fcf::EOP) => {
                let mcf = modulate_v21_hdlc(&[HdlcFrame::new(fcf::MCF, true, Vec::new())]);
                rtp.play_samples_collecting(&mcf, &bye_rx).await?;
                break;
            }
            _ => break,
        }
    }

    if pages.is_empty() {
        anyhow::bail!("no fax pages decoded from G.711 audio stream");
    }

    Ok(AudioReceiveOutcome::Received(ReceivedFax {
        pages,
        remote_station_id,
    }))
}

/// Send a T.30/T.4 fax over G.711 PCMU/PCMA RTP audio (CNG + V.21 300bps + V.27ter 2400bps).
/// Returns `AudioSendOutcome::SwitchedToT38` if the remote ATA/gateway sends a T.38 re-INVITE mid-call.
pub async fn send_fax_audio(
    socket: Arc<UdpSocket>,
    remote_addr: SocketAddr,
    peer_sip_ip: IpAddr,
    mode_rx: watch::Receiver<FaxMediaMode>,
    audio_pt: u8,
    station_id: &str,
    pages: &[FaxPage],
    timeout: Duration,
    bye_rx: watch::Receiver<bool>,
    progress: ProgressTx,
) -> anyhow::Result<AudioSendOutcome> {
    if pages.is_empty() {
        anyhow::bail!("cannot send 0-page fax");
    }

    let deadline = tokio::time::Instant::now() + timeout;
    let mut rtp = RtpFaxTransport::new(socket, remote_addr, peer_sip_ip, audio_pt);
    let mut remote_station_id: Option<String> = None;

    // 1. Play CNG (1100 Hz) while waiting for CSI + DIS
    let mut cng_cycle = Vec::new();
    append_tone(&mut cng_cycle, 1100.0, 500, 10000.0);
    append_silence(&mut cng_cycle, 2000);

    let mut remote_dis_fif: Vec<u8> = Vec::new();
    info!("Playing CNG 1100 Hz and negotiating V.21 T.30 over RTP (PT={audio_pt}) with {remote_addr}");
    progress.report(12, "calling (CNG)");
    loop {
        if *mode_rx.borrow() == FaxMediaMode::T38 {
            return Ok(AudioSendOutcome::SwitchedToT38);
        }
        if *bye_rx.borrow() {
            anyhow::bail!("call ended by remote before DIS received");
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("audio fax send timed out waiting for DIS");
        }
        let frames = rtp.play_samples_collecting(&cng_cycle, &bye_rx).await?;
        let mut got_dis = false;
        for f in frames {
            info!("Audio fax rx V.21 frame: fcf=0x{:02X} fif={:02X?}", f.fcf, f.fif);
            match fcf::base(f.fcf) {
                fcf::CSI => {
                    let id = f.parse_station_id();
                    if !id.is_empty() {
                        remote_station_id = Some(id);
                    }
                }
                fcf::DIS => {
                    remote_dis_fif = f.fif.clone();
                    got_dis = true;
                }
                fcf::DCN => anyhow::bail!("remote sent DCN"),
                _ => {}
            }
        }
        if got_dis {
            break;
        }
    }

    // Wait for remote's trailing V.21 DIS flags to finish + 75ms T.30 turnaround silence
    {
        let mut quiet = Vec::new();
        append_silence(&mut quiet, 220);
        let _ = rtp.play_samples_collecting(&quiet, &bye_rx).await;
    }

    // 2. Build DCS intersected with remote DIS capabilities:
    // - Byte 1: Group 3 (0x02), V.27ter 2400bps (0x00), Fine 196dpi (0x40 if DIS supports it)
    // - Byte 2: A4 1728px (0x00), Unlimited/B4 length (intersect 0x0C with DIS), 20ms min scanline (0x00)
    let dis_b1 = remote_dis_fif.get(1).copied().unwrap_or(0);
    let dis_b2 = remote_dis_fif.get(2).copied().unwrap_or(0);
    let dcs_b1 = 0x02 | (dis_b1 & 0x40);
    let dcs_b2 = dis_b2 & 0x08;
    let tsi = HdlcFrame::station_id(fcf::TSI, station_id);
    let dcs = HdlcFrame::new(fcf::DCS, true, vec![0x00, dcs_b1, dcs_b2]);
    let v21_dcs_audio = modulate_v21_hdlc(&[tsi.clone(), dcs.clone()]);
    let mut tcf_audio = Vec::new();
    append_silence(&mut tcf_audio, 75);
    tcf_audio.extend_from_slice(&modulate_v27_2400_long(&vec![0u8; 450]));

    let mut dcs_attempt = 0usize;
    loop {
        dcs_attempt += 1;
        if *mode_rx.borrow() == FaxMediaMode::T38 {
            return Ok(AudioSendOutcome::SwitchedToT38);
        }
        if *bye_rx.borrow() {
            anyhow::bail!("call ended by remote waiting for CFR");
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("audio fax send timed out waiting for CFR");
        }
        info!(
            "Sending TSI (fcf=0x{:02X}) + DCS (fcf=0x{:02X}, fif={:02X?}) over RTP (attempt {dcs_attempt})",
            tsi.fcf, dcs.fcf, dcs.fif
        );
        progress.report(22, format!("negotiating (TSI/DCS #{dcs_attempt})"));
        let mut frames = rtp.play_samples_collecting(&v21_dcs_audio, &bye_rx).await?;
        info!("Sending V.27ter 2400bps Long Training + 1.5s TCF over RTP (attempt {dcs_attempt})");
        progress.report(28, format!("training (TCF #{dcs_attempt})"));
        frames.extend(rtp.play_samples_collecting(&tcf_audio, &bye_rx).await?);
        if frames.is_empty() {
            info!("Waiting up to 3000ms for CFR/FTT...");
            frames = rtp.wait_for_hdlc(Duration::from_millis(3000), &bye_rx).await?;
        }
        let mut got_cfr = false;
        for f in frames {
            info!("Audio fax rx V.21 frame (post-TCF): fcf=0x{:02X} fif={:02X?}", f.fcf, f.fif);
            match fcf::base(f.fcf) {
                fcf::CFR => got_cfr = true,
                fcf::FTT => {
                    info!("Remote requested retrain (FTT); retrying TCF");
                }
                fcf::DCN => anyhow::bail!("remote sent DCN"),
                _ => {}
            }
        }
        if got_cfr {
            break;
        }
    }

    // 3. Modulate and send each page using V.27ter 2400bps (always Long Training per ITU-T T.30)
    let total_pages = pages.len();
    let mut idx = 0usize;
    let mut rtn_retries = 0usize;
    while idx < total_pages {
        let page = &pages[idx];
        let is_last = idx + 1 == total_pages;
        let start_pct = (35 + (idx * 57) / total_pages) as u8;
        let end_pct = (35 + ((idx + 1) * 57) / total_pages) as u8;
        let label = format!("sending page {}/{}", idx + 1, total_pages);
        progress.report(start_pct, label.clone());

        // Wait 250ms after CFR/MCF so remote finishes trailing V.21 flags and enables V.27ter rx
        let t4 = encode_t4_1d(page);
        let mut page_audio = Vec::new();
        append_silence(&mut page_audio, 250);
        page_audio.extend_from_slice(&modulate_v27_2400_long(&t4));
        append_silence(&mut page_audio, 80);
        rtp.play_samples_with_progress(
            &page_audio,
            &bye_rx,
            Some(SendProgress {
                tx: &progress,
                start_pct,
                end_pct,
                label,
                remaining_pages: total_pages - idx - 1,
            }),
        )
        .await?;

        let post_fcf = if is_last { fcf::EOP } else { fcf::MPS };
        let post_audio = modulate_v21_hdlc(&[HdlcFrame::new(post_fcf, true, Vec::new())]);
        let mut page_outcome = None;

        for _post_try in 0..3 {
            if *bye_rx.borrow() {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!("audio fax send timed out waiting for MCF");
            }
            let mut frames = rtp.play_samples_collecting(&post_audio, &bye_rx).await?;
            if frames.is_empty() {
                frames = rtp.wait_for_hdlc(Duration::from_millis(3000), &bye_rx).await?;
            }
            for f in frames {
                info!("Audio fax rx V.21 frame (post-page): fcf=0x{:02X}", f.fcf);
                let base = fcf::base(f.fcf);
                if matches!(base, fcf::MCF | fcf::RTP | fcf::RTN | fcf::DCN) {
                    page_outcome = Some(base);
                }
            }
            if page_outcome.is_some() {
                break;
            }
        }

        match page_outcome {
            Some(fcf::MCF) => {
                info!("Sent audio fax page {}/{} (MCF confirmed)", idx + 1, total_pages);
                idx += 1;
                rtn_retries = 0;
            }
            Some(fcf::RTP) => {
                info!("Sent audio fax page {}/{} (RTP confirmed)", idx + 1, total_pages);
                idx += 1;
                rtn_retries = 0;
                if idx < total_pages {
                    // Retrain before next page per ITU-T T.30
                    let mut quiet = Vec::new();
                    append_silence(&mut quiet, 220);
                    let _ = rtp.play_samples_collecting(&quiet, &bye_rx).await;
                    let _ = rtp.play_samples_collecting(&v21_dcs_audio, &bye_rx).await?;
                    let _ = rtp.play_samples_collecting(&tcf_audio, &bye_rx).await?;
                    let _ = rtp.wait_for_hdlc(Duration::from_millis(3000), &bye_rx).await?;
                }
            }
            Some(fcf::RTN) => {
                rtn_retries += 1;
                if rtn_retries >= 3 {
                    anyhow::bail!("remote rejected page {} three times (RTN)", idx + 1);
                }
                info!("Remote requested retrain + page retransmit (RTN #{rtn_retries}); retraining");
                let mut quiet = Vec::new();
                append_silence(&mut quiet, 220);
                let _ = rtp.play_samples_collecting(&quiet, &bye_rx).await;
                let _ = rtp.play_samples_collecting(&v21_dcs_audio, &bye_rx).await?;
                let mut frames = rtp.play_samples_collecting(&tcf_audio, &bye_rx).await?;
                if frames.is_empty() {
                    frames = rtp.wait_for_hdlc(Duration::from_millis(3000), &bye_rx).await?;
                }
                let got_cfr = frames.iter().any(|f| fcf::base(f.fcf) == fcf::CFR);
                if !got_cfr {
                    anyhow::bail!("failed to obtain CFR after RTN retrain");
                }
            }
            Some(fcf::DCN) => anyhow::bail!("remote sent DCN after page"),
            _ => anyhow::bail!("audio fax send timed out waiting for MCF"),
        }
    }

    let dcn = modulate_v21_hdlc(&[HdlcFrame::new(fcf::DCN, true, Vec::new())]);
    let _ = rtp.play_samples_collecting(&dcn, &bye_rx).await;

    Ok(AudioSendOutcome::Sent(SendFaxResult {
        remote_station_id,
        pages_sent: pages.len(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulaw_roundtrip_sanity() {
        for &val in &[0i16, 1000, -1000, 12000, -12000] {
            let enc = ulaw_encode(val);
            let dec = ulaw_decode(enc);
            assert!((val as i32 - dec as i32).abs() < 600);
        }
    }
}
