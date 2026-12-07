use crate::fax::{FaxPage, ProgressTx};
use crate::fax::t4::{decode_t4_1d, encode_t4_1d};
use crate::fax::t38::{DataField, FieldType, IfpPacket, T30DataRate, T30Indicator, UdptlPacket};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tracing::{debug, info, warn};

/// T.30 Facsimile Control Field (FCF) base codes (X-bit = 0).
/// Per ITU-T T.30 §5.3.6.1, caller/sender responses to DIS set the X-bit (`| 0x01`).
pub mod fcf {
    pub const DIS: u8 = 0x80;
    pub const CSI: u8 = 0x40;
    pub const NSF: u8 = 0x20;
    pub const DCS: u8 = 0x82;
    pub const TSI: u8 = 0x42;
    pub const CFR: u8 = 0x84;
    pub const FTT: u8 = 0x44;
    pub const MPS: u8 = 0x4E;
    pub const EOP: u8 = 0x2E;
    pub const EOM: u8 = 0x8E;
    pub const MCF: u8 = 0x8C;
    pub const RTN: u8 = 0x4C;
    pub const RTP: u8 = 0xCC;
    pub const DCN: u8 = 0xFA;

    /// Set the X-bit (bit 1 = 0x01) for commands sent in response to DIS.
    #[inline]
    pub const fn with_x(code: u8) -> u8 {
        code | 0x01
    }

    /// Mask off the X-bit (bit 1 = 0x01) when matching received FCF codes.
    #[inline]
    pub const fn base(code: u8) -> u8 {
        code & 0xFE
    }
}

#[derive(Debug, Clone)]
pub struct HdlcFrame {
    pub is_final: bool,
    pub fcf: u8,
    pub fif: Vec<u8>,
}

impl HdlcFrame {
    pub fn new(fcf: u8, is_final: bool, fif: Vec<u8>) -> Self {
        Self { is_final, fcf, fif }
    }

    /// Encode a 20-byte T.30 CSI/TSI station ID (ITU-T T.30 §5.3.6.2.4:
    /// right-justified, space-padded to 20 bytes, transmitted least-significant digit first).
    pub fn station_id(fcf: u8, station_id: &str) -> Self {
        let mut buf = vec![b' '; 20];
        let trimmed = station_id.trim();
        let bytes = trimmed.as_bytes();
        let copy_len = bytes.len().min(20);
        // Reverse so least-significant (rightmost) character is transmitted first
        for i in 0..copy_len {
            buf[i] = bytes[copy_len - 1 - i];
        }
        Self::new(fcf, false, buf)
    }

    /// Parse a T.30 CSI/TSI station ID back into normal left-to-right order.
    pub fn parse_station_id(&self) -> String {
        let reversed: Vec<u8> = self.fif.iter().copied().rev().collect();
        String::from_utf8_lossy(&reversed).trim().to_string()
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut frame = Vec::with_capacity(5 + self.fif.len());
        frame.push(0xFF); // Address
        frame.push(if self.is_final { 0x13 } else { 0x03 }); // Control
        frame.push(self.fcf);
        frame.extend_from_slice(&self.fif);
        let fcs = crc16_ccitt(&frame);
        frame.extend_from_slice(&fcs.to_le_bytes());
        frame
    }

    /// Decode an HDLC frame with strict CRC-16-CCITT FCS verification (for V.21 audio).
    pub fn decode_with_fcs(raw: &[u8]) -> Option<Self> {
        if raw.len() < 5 {
            return None;
        }
        let candidate_fcs = u16::from_le_bytes([raw[raw.len() - 2], raw[raw.len() - 1]]);
        let body = &raw[..raw.len() - 2];
        if candidate_fcs != crc16_ccitt(body) {
            return None;
        }
        if body[0] != 0xFF {
            return None;
        }
        let is_final = (body[1] & 0x10) != 0;
        let fcf = body[2];
        let fif = body[3..].to_vec();
        Some(Self { is_final, fcf, fif })
    }

    /// Decode an HDLC frame from T.38 `HdlcFcsOk` (where FCS may already be stripped).
    pub fn decode(raw: &[u8]) -> Option<Self> {
        if let Some(strict) = Self::decode_with_fcs(raw) {
            return Some(strict);
        }
        if raw.len() < 3 || raw[0] != 0xFF {
            return None;
        }
        let is_final = (raw[1] & 0x10) != 0;
        let fcf = raw[2];
        let fif = raw[3..].to_vec();
        Some(Self { is_final, fcf, fif })
    }
}

fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in data {
        crc ^= b as u16;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0x8408;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

#[derive(Debug)]
pub struct ReceivedFax {
    pub pages: Vec<FaxPage>,
    pub remote_station_id: Option<String>,
}

#[derive(Debug)]
pub struct SendFaxResult {
    pub remote_station_id: Option<String>,
    pub pages_sent: usize,
}

struct UdptlTransport {
    socket: Arc<UdpSocket>,
    remote_addr: Option<SocketAddr>,
    tx_seq: u16,
    redundancy: usize,
    recent_tx: VecDeque<Vec<u8>>,
    next_expected_rx_seq: Option<u16>,
    rx_queue: VecDeque<IfpPacket>,
}

impl UdptlTransport {
    fn new(socket: Arc<UdpSocket>, remote_addr: Option<SocketAddr>, redundancy: usize) -> Self {
        Self {
            socket,
            remote_addr,
            tx_seq: 0,
            redundancy,
            recent_tx: VecDeque::with_capacity(redundancy + 1),
            next_expected_rx_seq: None,
            rx_queue: VecDeque::new(),
        }
    }

    async fn send_ifp(&mut self, ifp: &IfpPacket) -> anyhow::Result<()> {
        let Some(dest) = self.remote_addr else {
            return Ok(());
        };
        let primary = ifp.encode();
        let secondary: Vec<Vec<u8>> = self
            .recent_tx
            .iter()
            .rev()
            .take(self.redundancy)
            .cloned()
            .collect();

        let pkt = UdptlPacket {
            seq_number: self.tx_seq,
            primary_ifp: primary.clone(),
            secondary_ifps: secondary,
        };
        self.tx_seq = self.tx_seq.wrapping_add(1);

        if self.redundancy > 0 {
            if self.recent_tx.len() >= self.redundancy {
                self.recent_tx.pop_front();
            }
            self.recent_tx.push_back(primary);
        }

        self.socket.send_to(&pkt.encode(), dest).await?;
        Ok(())
    }

    async fn send_hdlc_frames(&mut self, frames: &[HdlcFrame]) -> anyhow::Result<()> {
        self.send_ifp(&IfpPacket::T30Indicator(T30Indicator::V21Preamble))
            .await?;
        let mut fields = Vec::with_capacity(frames.len());
        for (idx, frame) in frames.iter().enumerate() {
            let is_last = idx + 1 == frames.len();
            fields.push(DataField {
                field_type: if is_last {
                    FieldType::HdlcFcsOkSigEnd
                } else {
                    FieldType::HdlcFcsOk
                },
                data: frame.encode(),
            });
        }
        self.send_ifp(&IfpPacket::T30Data {
            rate: T30DataRate::V21,
            fields,
        })
        .await
    }

    async fn recv_ifp(&mut self, timeout: Duration) -> anyhow::Result<Option<IfpPacket>> {
        if let Some(pkt) = self.rx_queue.pop_front() {
            return Ok(Some(pkt));
        }

        let mut buf = [0u8; 4096];
        let Ok(res) = tokio::time::timeout(timeout, self.socket.recv_from(&mut buf)).await else {
            return Ok(None);
        };
        let (len, src) = res?;
        if self.remote_addr.is_none() {
            self.remote_addr = Some(src);
        }

        let Some(udptl) = UdptlPacket::decode(&buf[..len]) else {
            return Ok(None);
        };

        // Recover missed packets from secondary_ifps if there's a sequence gap
        if let Some(expected) = self.next_expected_rx_seq {
            if udptl.seq_number > expected {
                let gap = (udptl.seq_number - expected) as usize;
                let recover_count = gap.min(udptl.secondary_ifps.len());
                for i in (0..recover_count).rev() {
                    if let Some(ifp) = IfpPacket::decode(&udptl.secondary_ifps[i]) {
                        self.rx_queue.push_back(ifp);
                    }
                }
            } else if udptl.seq_number < expected {
                // Duplicate / old packet
                return Ok(None);
            }
        }
        self.next_expected_rx_seq = Some(udptl.seq_number.wrapping_add(1));

        if let Some(primary) = IfpPacket::decode(&udptl.primary_ifp) {
            self.rx_queue.push_back(primary);
        }
        Ok(self.rx_queue.pop_front())
    }
}

/// Receive a fax over T.38 UDPTL.
pub async fn receive_fax(
    socket: Arc<UdpSocket>,
    mut remote_addr_rx: watch::Receiver<Option<SocketAddr>>,
    station_id: &str,
    redundancy: usize,
    timeout: Duration,
    bye_rx: watch::Receiver<bool>,
    progress: ProgressTx,
) -> anyhow::Result<ReceivedFax> {
    let initial_remote = *remote_addr_rx.borrow();
    let mut tx = UdptlTransport::new(socket, initial_remote, redundancy);
    let deadline = tokio::time::Instant::now() + timeout;

    let mut remote_station_id: Option<String> = None;
    let mut pages: Vec<FaxPage> = Vec::new();
    progress.report(10, "negotiating (T.38 DIS)");

    // Send CED + CSI + DIS until we receive DCS from sender
    let csi = HdlcFrame::station_id(fcf::CSI, station_id);
    // Standard 3-byte DIS (LSB-first wire order): Group 3, V.27ter/V.29/V.17, A4 1728px, unlimited length
    let dis = HdlcFrame::new(fcf::DIS, true, vec![0x00, 0xEE, 0xF8]);

    tx.send_ifp(&IfpPacket::T30Indicator(T30Indicator::Ced))
        .await?;
    tx.send_hdlc_frames(&[csi.clone(), dis.clone()]).await?;

    let mut last_dis_sent = tokio::time::Instant::now();
    loop {
        if *bye_rx.borrow() {
            anyhow::bail!("call ended by remote before fax negotiation completed");
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("T.30 receive timed out waiting for DCS");
        }
        if let Some(updated_remote) = *remote_addr_rx.borrow_and_update() {
            tx.remote_addr = Some(updated_remote);
        }
        if last_dis_sent.elapsed() >= Duration::from_millis(1200) && tx.remote_addr.is_some() {
            tx.send_hdlc_frames(&[csi.clone(), dis.clone()]).await?;
            last_dis_sent = tokio::time::Instant::now();
        }

        if let Some(IfpPacket::T30Data { fields, .. }) =
            tx.recv_ifp(Duration::from_millis(250)).await?
        {
            let mut got_dcs = false;
            for f in fields {
                if let Some(frame) = HdlcFrame::decode(&f.data) {
                    match fcf::base(frame.fcf) {
                        fcf::TSI => {
                            let id = frame.parse_station_id();
                            if !id.is_empty() {
                                remote_station_id = Some(id);
                            }
                        }
                        fcf::DCS => {
                            got_dcs = true;
                        }
                        fcf::DCN => {
                            anyhow::bail!("remote sent DCN during negotiation");
                        }
                        _ => {}
                    }
                }
            }
            if got_dcs {
                break;
            }
        }
    }

    // Send CFR (Confirmation to Receive)
    tx.send_hdlc_frames(&[HdlcFrame::new(fcf::CFR, true, Vec::new())])
        .await?;
    debug!("T.30 receiver sent CFR");
    progress.report(30, "receiving page 1");

    // Receive pages
    loop {
        let mut page_t4_bytes = Vec::new();
        let mut sig_end = false;
        let cur_page_num = pages.len() + 1;

        while !sig_end {
            if *bye_rx.borrow() {
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!("T.30 receive timed out during page data");
            }
            if let Some(ifp) = tx.recv_ifp(Duration::from_millis(300)).await? {
                if let IfpPacket::T30Data { fields, .. } = ifp {
                    for f in fields {
                        match f.field_type {
                            FieldType::T4NonEcmData => {
                                page_t4_bytes.extend_from_slice(&f.data);
                                let est = (30 + (page_t4_bytes.len() / 200).min(55)) as u8;
                                progress.report(est, format!("receiving page {cur_page_num}"));
                            }
                            FieldType::T4NonEcmSigEnd => {
                                page_t4_bytes.extend_from_slice(&f.data);
                                sig_end = true;
                            }
                            _ => {}
                        }
                    }
                }
            }
        }

        if !page_t4_bytes.is_empty() {
            let page = decode_t4_1d(&page_t4_bytes);
            info!(
                "Decoded received fax page {} ({}x{})",
                pages.len() + 1,
                page.width,
                page.height
            );
            pages.push(page);
        }

        // Wait for MPS or EOP
        let mut post_msg = None;
        while post_msg.is_none() {
            if *bye_rx.borrow() {
                post_msg = Some(fcf::EOP);
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!("T.30 receive timed out waiting for MPS/EOP");
            }
            if let Some(IfpPacket::T30Data { fields, .. }) =
                tx.recv_ifp(Duration::from_millis(300)).await?
            {
                for f in fields {
                    if let Some(frame) = HdlcFrame::decode(&f.data) {
                        let base = fcf::base(frame.fcf);
                        if matches!(base, fcf::MPS | fcf::EOP | fcf::EOM | fcf::DCN) {
                            post_msg = Some(base);
                        }
                    }
                }
            }
        }

        match post_msg {
            Some(fcf::MPS) | Some(fcf::EOM) => {
                tx.send_hdlc_frames(&[HdlcFrame::new(fcf::MCF, true, Vec::new())])
                    .await?;
                continue;
            }
            Some(fcf::EOP) => {
                tx.send_hdlc_frames(&[HdlcFrame::new(fcf::MCF, true, Vec::new())])
                    .await?;
                // Briefly wait for DCN or BYE
                let _ = tokio::time::timeout(Duration::from_millis(500), async {
                    while let Ok(Some(_)) = tx.recv_ifp(Duration::from_millis(150)).await {
                        if *bye_rx.borrow() {
                            break;
                        }
                    }
                })
                .await;
                break;
            }
            _ => break,
        }
    }

    if pages.is_empty() {
        anyhow::bail!("no fax pages received");
    }

    Ok(ReceivedFax {
        pages,
        remote_station_id,
    })
}

/// Send a multi-page fax over T.38 UDPTL.
pub async fn send_fax(
    socket: Arc<UdpSocket>,
    remote_addr: SocketAddr,
    station_id: &str,
    pages: &[FaxPage],
    redundancy: usize,
    timeout: Duration,
    bye_rx: watch::Receiver<bool>,
    progress: ProgressTx,
) -> anyhow::Result<SendFaxResult> {
    if pages.is_empty() {
        anyhow::bail!("cannot send 0-page fax");
    }

    let mut tx = UdptlTransport::new(socket, Some(remote_addr), redundancy);
    let deadline = tokio::time::Instant::now() + timeout;
    let mut remote_station_id: Option<String> = None;
    progress.report(12, "negotiating (T.38 CNG)");

    let mut remote_dis_fif: Vec<u8> = Vec::new();
    // Send CNG while waiting for CSI + DIS from receiver
    tx.send_ifp(&IfpPacket::T30Indicator(T30Indicator::Cng))
        .await?;
    let mut last_cng = tokio::time::Instant::now();

    loop {
        if *bye_rx.borrow() {
            anyhow::bail!("call ended by remote before DIS received");
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("T.30 send timed out waiting for DIS");
        }
        if last_cng.elapsed() >= Duration::from_millis(1000) {
            tx.send_ifp(&IfpPacket::T30Indicator(T30Indicator::Cng))
                .await?;
            last_cng = tokio::time::Instant::now();
        }
        if let Some(IfpPacket::T30Data { fields, .. }) =
            tx.recv_ifp(Duration::from_millis(250)).await?
        {
            let mut got_dis = false;
            for f in fields {
                if let Some(frame) = HdlcFrame::decode(&f.data) {
                    match fcf::base(frame.fcf) {
                        fcf::CSI => {
                            let id = frame.parse_station_id();
                            if !id.is_empty() {
                                remote_station_id = Some(id);
                            }
                        }
                        fcf::DIS => {
                            remote_dis_fif = frame.fif.clone();
                            got_dis = true;
                        }
                        fcf::DCN => anyhow::bail!("remote sent DCN"),
                        _ => {}
                    }
                }
            }
            if got_dis {
                break;
            }
        }
    }

    // Send TSI + DCS (X=0 per ITU-T T.30 §5.3.6.1 Note 1, intersected with remote DIS), wait for CFR
    progress.report(22, "negotiating (T.38 DCS)");
    let dis_b1 = remote_dis_fif.get(1).copied().unwrap_or(0);
    let dis_b2 = remote_dis_fif.get(2).copied().unwrap_or(0);
    let tsi = HdlcFrame::station_id(fcf::TSI, station_id);
    let dcs = HdlcFrame::new(fcf::DCS, true, vec![0x00, 0x02 | (dis_b1 & 0x40), dis_b2 & 0x08]);
    tx.send_hdlc_frames(&[tsi.clone(), dcs.clone()]).await?;
    let mut last_dcs = tokio::time::Instant::now();

    loop {
        if *bye_rx.borrow() {
            anyhow::bail!("call ended by remote waiting for CFR");
        }
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!("T.30 send timed out waiting for CFR");
        }
        if last_dcs.elapsed() >= Duration::from_millis(1200) {
            tx.send_hdlc_frames(&[tsi.clone(), dcs.clone()]).await?;
            last_dcs = tokio::time::Instant::now();
        }
        if let Some(IfpPacket::T30Data { fields, .. }) =
            tx.recv_ifp(Duration::from_millis(250)).await?
        {
            let mut got_cfr = false;
            for f in fields {
                if let Some(frame) = HdlcFrame::decode(&f.data) {
                    match fcf::base(frame.fcf) {
                        fcf::CFR => got_cfr = true,
                        fcf::FTT => anyhow::bail!("remote rejected training (FTT)"),
                        fcf::DCN => anyhow::bail!("remote sent DCN"),
                        _ => {}
                    }
                }
            }
            if got_cfr {
                break;
            }
        }
    }

    // Send each page
    let total_pages = pages.len();
    let send_started = tokio::time::Instant::now();
    let mut last_pct = 255u8;
    let mut last_eta: Option<u64> = None;
    for (idx, page) in pages.iter().enumerate() {
        let is_last = idx + 1 == total_pages;
        tx.send_ifp(&IfpPacket::T30Indicator(T30Indicator::V17_14400ShortTraining))
            .await?;

        let t4_bytes = encode_t4_1d(page);
        let chunk_size = 160;
        let chunks: Vec<&[u8]> = t4_bytes.chunks(chunk_size).collect();
        let total_chunks = chunks.len().max(1);
        for (cidx, chunk) in chunks.iter().enumerate() {
            let last_chunk = cidx + 1 == chunks.len();
            tx.send_ifp(&IfpPacket::T30Data {
                rate: T30DataRate::V17_14400,
                fields: vec![DataField {
                    field_type: if last_chunk {
                        FieldType::T4NonEcmSigEnd
                    } else {
                        FieldType::T4NonEcmData
                    },
                    data: chunk.to_vec(),
                }],
            })
            .await?;
            let frac = (idx as f64 + (cidx + 1) as f64 / total_chunks as f64) / total_pages as f64;
            let pct = (30.0 + frac * 62.0) as u8;
            let elapsed = send_started.elapsed().as_secs_f64();
            let eta_secs = if frac > 0.01 && elapsed >= 0.25 {
                let total_est = elapsed / frac;
                Some((total_est - elapsed).max(0.0).ceil() as u64)
            } else {
                None
            };
            if pct != last_pct || eta_secs != last_eta {
                last_pct = pct;
                last_eta = eta_secs;
                progress.report_with_eta(
                    pct,
                    format!("sending page {}/{}", idx + 1, total_pages),
                    eta_secs,
                );
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        // Send MPS or EOP (X=0) and wait for MCF
        let post_fcf = if is_last { fcf::EOP } else { fcf::MPS };
        let post_frame = HdlcFrame::new(post_fcf, true, Vec::new());
        tx.send_hdlc_frames(std::slice::from_ref(&post_frame)).await?;
        let mut last_post = tokio::time::Instant::now();

        loop {
            if *bye_rx.borrow() {
                warn!("Remote hung up before MCF on page {}", idx + 1);
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!("T.30 send timed out waiting for MCF");
            }
            if last_post.elapsed() >= Duration::from_millis(1200) {
                tx.send_hdlc_frames(std::slice::from_ref(&post_frame)).await?;
                last_post = tokio::time::Instant::now();
            }
            if let Some(IfpPacket::T30Data { fields, .. }) =
                tx.recv_ifp(Duration::from_millis(250)).await?
            {
                let mut got_mcf = false;
                for f in fields {
                    if let Some(frame) = HdlcFrame::decode(&f.data) {
                        match fcf::base(frame.fcf) {
                            fcf::MCF => got_mcf = true,
                            fcf::RTN => anyhow::bail!("remote requested retrain (RTN)"),
                            fcf::DCN => anyhow::bail!("remote sent DCN"),
                            _ => {}
                        }
                    }
                }
                if got_mcf {
                    break;
                }
            }
        }
        info!("Sent fax page {}/{}", idx + 1, pages.len());
    }

    // Send DCN (X=0)
    let _ = tx
        .send_hdlc_frames(&[HdlcFrame::new(fcf::DCN, true, Vec::new())])
        .await;

    Ok(SendFaxResult {
        remote_station_id,
        pages_sent: pages.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdlc_station_id_and_x_bit_spec() {
        let tsi = HdlcFrame::station_id(fcf::with_x(fcf::TSI), "12345");
        assert_eq!(tsi.fcf, 0x43);
        assert_eq!(fcf::base(tsi.fcf), fcf::TSI);
        // Least-significant digit '5' transmitted first per ITU-T T.30 §5.3.6.2.4
        assert_eq!(&tsi.fif[..5], b"54321");
        assert_eq!(tsi.parse_station_id(), "12345");

        let raw = tsi.encode();
        let decoded = HdlcFrame::decode_with_fcs(&raw).unwrap();
        assert_eq!(decoded.fcf, 0x43);
        assert_eq!(decoded.parse_station_id(), "12345");

        // Corrupt a byte -> strict FCS decode must reject it
        let mut bad = raw.clone();
        bad[3] ^= 0x01;
        assert!(HdlcFrame::decode_with_fcs(&bad).is_none());
    }
}
