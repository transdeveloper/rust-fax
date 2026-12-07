use std::f64::consts::PI;

const SAMPLE_RATE: f64 = 8000.0;
const BAUD: f64 = 1200.0;
const CARRIER_HZ: f64 = 1800.0;
const RRC_ALPHA: f64 = 0.5;
const RRC_SPAN_SYMS: isize = 6;

struct Scrambler {
    reg: u8,
    same_count: u8,
    hist: u16,
}

impl Scrambler {
    fn new(init: u8) -> Self {
        Self {
            reg: init & 0x7F,
            same_count: 0,
            hist: 0,
        }
    }

    /// ITU-T V.27ter §2.3 self-synchronizing scrambler: 1 + x^-6 + x^-7
    /// with the Figure 2/V.27ter repeating-pattern guard (8, 9, 12 bit periodicity check).
    fn scramble(&mut self, bit: u8) -> u8 {
        let b6 = (self.reg >> 5) & 1;
        let b7 = (self.reg >> 6) & 1;
        let mut inv = 0u8;
        if self.same_count >= 33 {
            inv = 1;
            self.same_count = 0;
        }
        let out = (bit ^ b6 ^ b7 ^ inv) & 1;

        let b8 = ((self.hist >> 7) & 1) as u8;
        let b9 = ((self.hist >> 8) & 1) as u8;
        let b12 = ((self.hist >> 11) & 1) as u8;
        if out == b8 || out == b9 || out == b12 {
            self.same_count += 1;
        } else {
            self.same_count = 0;
        }

        self.reg = ((self.reg << 1) | out) & 0x7F;
        self.hist = (self.hist << 1) | (out as u16);
        out
    }

    fn descramble(&mut self, bit: u8) -> u8 {
        let in_bit = bit & 1;
        let b6 = (self.reg >> 5) & 1;
        let b7 = (self.reg >> 6) & 1;
        let mut inv = 0u8;
        if self.same_count >= 33 {
            inv = 1;
            self.same_count = 0;
        }
        let out = (in_bit ^ b6 ^ b7 ^ inv) & 1;

        let b8 = ((self.hist >> 7) & 1) as u8;
        let b9 = ((self.hist >> 8) & 1) as u8;
        let b12 = ((self.hist >> 11) & 1) as u8;
        if in_bit == b8 || in_bit == b9 || in_bit == b12 {
            self.same_count += 1;
        } else {
            self.same_count = 0;
        }

        self.reg = ((self.reg << 1) | in_bit) & 0x7F;
        self.hist = (self.hist << 1) | (in_bit as u16);
        out
    }
}

/// Root-Raised-Cosine (RRC) impulse response h(x) where x is normalized symbol time t / T.
fn rrc(x: f64) -> f64 {
    let ax = x.abs();
    if ax < 1.0e-7 {
        1.0 - RRC_ALPHA + (4.0 * RRC_ALPHA / PI)
    } else if (ax - 1.0 / (4.0 * RRC_ALPHA)).abs() < 1.0e-7 {
        (RRC_ALPHA / 2.0_f64.sqrt())
            * ((1.0 + 2.0 / PI) * (PI / (4.0 * RRC_ALPHA)).sin()
                + (1.0 - 2.0 / PI) * (PI / (4.0 * RRC_ALPHA)).cos())
    } else {
        let num = (PI * x * (1.0 - RRC_ALPHA)).sin()
            + 4.0 * RRC_ALPHA * x * (PI * x * (1.0 + RRC_ALPHA)).cos();
        let den = PI * x * (1.0 - (4.0 * RRC_ALPHA * x).powi(2));
        num / den
    }
}

/// ITU-T V.27ter Table 2/V.27ter (2400 bps Gray-coded 4-PSK phase changes).
fn dibit_to_phase_step(b0: u8, b1: u8) -> f64 {
    match (b0 & 1, b1 & 1) {
        (0, 0) => 0.0,
        (0, 1) => PI / 2.0,
        (1, 1) => PI,
        (1, 0) => 3.0 * PI / 2.0,
        _ => 0.0,
    }
}

fn phase_step_to_dibit(dtheta: f64) -> (u8, u8) {
    let mut a = dtheta.rem_euclid(2.0 * PI);
    if a > 7.0 * PI / 4.0 {
        a -= 2.0 * PI;
    }
    if a < PI / 4.0 {
        (0, 0)
    } else if a < 3.0 * PI / 4.0 {
        (0, 1)
    } else if a < 5.0 * PI / 4.0 {
        (1, 1)
    } else {
        (1, 0)
    }
}

/// Modulate TCF or page data with ITU-T V.27ter 2400 bps **Long Training** (Table 4/V.27ter):
/// - Segment 1: 185 ms unmodulated 1800 Hz carrier (222 symbols)
/// - Segment 2: 20 ms no transmitted energy (24 symbols)
/// - Segment 3: 50 symbols of 180° phase reversals
/// - Segment 4: 1074 symbols of 2-phase (0°/180° differential) equalizer conditioning (`scramble(1)` from `0x3C`)
/// - Segment 5: 8 symbols of scrambled binary 1s (4-PSK, continuing scrambler)
/// - Payload bytes (MSB-first)
pub fn modulate_v27_2400_long(data: &[u8]) -> Vec<i16> {
    modulate_v27_2400_inner(data, true)
}

/// Modulate page data with ITU-T V.27ter 2400 bps **Short Training** (Table 4/V.27ter):
/// - Segment 3: 14 symbols of 180° phase reversals
/// - Segment 4: 58 symbols of 2-phase (0°/180° differential) equalizer conditioning (`scramble(1)` from `0x3C`)
/// - Segment 5: 8 symbols of scrambled binary 1s (4-PSK, continuing scrambler)
/// - Payload bytes (MSB-first)
pub fn modulate_v27_2400_short(data: &[u8]) -> Vec<i16> {
    modulate_v27_2400_inner(data, false)
}

pub fn modulate_v27_2400(data: &[u8]) -> Vec<i16> {
    modulate_v27_2400_long(data)
}

fn modulate_v27_2400_inner(data: &[u8], long_training: bool) -> Vec<i16> {
    // Baseband complex constellation points (I, Q) at 1200 baud
    let mut syms: Vec<(f64, f64)> = Vec::new();
    let mut cur_phase = 0.0_f64;

    if long_training {
        // Segment 1: 222 symbols (185 ms) unmodulated carrier
        for _ in 0..222 {
            syms.push((cur_phase.cos(), cur_phase.sin()));
        }
        // Segment 2: 24 symbols (20 ms) silence (0, 0)
        for _ in 0..24 {
            syms.push((0.0, 0.0));
        }
    }

    // Segment 3: 180-degree phase reversals (50 long / 14 short per Table 4/V.27ter)
    let seg3_syms = if long_training { 50 } else { 14 };
    for _ in 0..seg3_syms {
        cur_phase = (cur_phase + PI).rem_euclid(2.0 * PI);
        syms.push((cur_phase.cos(), cur_phase.sin()));
    }

    // Segment 4: 2-phase equalizer conditioning (1074 long / 58 short per ITU-T V.27ter §2.5.1.1)
    // Initial state 0x3C (0,0,1,1,1,1,0 -> initial 7 bits: 0,1,1,1,0,1,1); 0 -> +0°, 1 -> +180°
    let seg4_syms = if long_training { 1074 } else { 58 };
    let mut scrambler = Scrambler::new(0x3C);
    for _ in 0..seg4_syms {
        let bit = scrambler.scramble(1);
        if bit == 1 {
            cur_phase = (cur_phase + PI).rem_euclid(2.0 * PI);
        }
        syms.push((cur_phase.cos(), cur_phase.sin()));
    }

    // Segment 5: 8 symbols (16 bits) of scrambled binary 1s (continuing scrambler!)
    for _ in 0..8 {
        let b0 = scrambler.scramble(1);
        let b1 = scrambler.scramble(1);
        cur_phase = (cur_phase + dibit_to_phase_step(b0, b1)).rem_euclid(2.0 * PI);
        syms.push((cur_phase.cos(), cur_phase.sin()));
    }

    // Payload bytes (MSB-first per byte)
    let mut payload_bits: Vec<u8> = Vec::with_capacity(data.len() * 8 + 8);
    for &byte in data {
        for bit_idx in (0..8).rev() {
            payload_bits.push((byte >> bit_idx) & 1);
        }
    }
    if payload_bits.len() % 2 != 0 {
        payload_bits.push(0);
    }

    for pair in payload_bits.chunks_exact(2) {
        let b0 = scrambler.scramble(pair[0]);
        let b1 = scrambler.scramble(pair[1]);
        cur_phase = (cur_phase + dibit_to_phase_step(b0, b1)).rem_euclid(2.0 * PI);
        syms.push((cur_phase.cos(), cur_phase.sin()));
    }

    // Trailing 8 symbols of carrier turn-off guard
    for _ in 0..8 {
        syms.push((cur_phase.cos(), cur_phase.sin()));
    }

    // Root-Raised-Cosine baseband pulse shaping + 1800 Hz quadrature upconversion
    let samples_per_sym = SAMPLE_RATE / BAUD;
    let total_samples = ((syms.len() + (RRC_SPAN_SYMS as usize)) as f64 * samples_per_sym).ceil() as usize;
    let mut out = Vec::with_capacity(total_samples);
    let delay_syms = RRC_SPAN_SYMS as f64;

    for n in 0..total_samples {
        let t = (n as f64) / SAMPLE_RATE;
        let sym_time = t * BAUD - delay_syms;
        let center_k = sym_time.round() as isize;

        let mut i_bb = 0.0_f64;
        let mut q_bb = 0.0_f64;
        for k in (center_k - RRC_SPAN_SYMS)..=(center_k + RRC_SPAN_SYMS) {
            if k >= 0 && (k as usize) < syms.len() {
                let (si, sq) = syms[k as usize];
                if si != 0.0 || sq != 0.0 {
                    let w = rrc(sym_time - (k as f64));
                    i_bb += si * w;
                    q_bb += sq * w;
                }
            }
        }

        let carrier_arg = 2.0 * PI * CARRIER_HZ * t;
        // Re{ (I + jQ) * e^(j 2π f_c t) } = I cos(ωt) - Q sin(ωt)
        let rf = i_bb * carrier_arg.cos() - q_bb * carrier_arg.sin();
        let scaled = (rf * 8500.0).clamp(-32000.0, 32000.0);
        out.push(scaled as i16);
    }

    out
}

/// Demodulate a V.27ter 2400 bps DPSK PCM buffer (long or short training) back into T.4 page bytes.
pub fn demodulate_v27_2400(samples: &[i16]) -> Vec<u8> {
    if samples.len() < 400 {
        return Vec::new();
    }

    // 1. Quadrature downconversion to baseband I[n], Q[n] at 8 kHz
    let mut bb_i = Vec::with_capacity(samples.len());
    let mut bb_q = Vec::with_capacity(samples.len());
    for (n, &s) in samples.iter().enumerate() {
        let t = (n as f64) / SAMPLE_RATE;
        let arg = 2.0 * PI * CARRIER_HZ * t;
        let x = s as f64;
        bb_i.push(2.0 * x * arg.cos());
        bb_q.push(-2.0 * x * arg.sin());
    }

    // 2. Precompute RRC matched filter taps at 8 kHz
    let samples_per_sym = SAMPLE_RATE / BAUD;
    let half_taps = (RRC_SPAN_SYMS as f64 * samples_per_sym).ceil() as isize;
    let taps: Vec<f64> = (-half_taps..=half_taps)
        .map(|m| rrc((m as f64) / samples_per_sym))
        .collect();

    let mf_at = |sample_pos: f64| -> (f64, f64) {
        let center = sample_pos.round() as isize;
        let frac = sample_pos - (center as f64);
        let mut acc_i = 0.0;
        let mut acc_q = 0.0;
        for (ti, m) in (-half_taps..=half_taps).enumerate() {
            let idx = center + m;
            if idx >= 0 && (idx as usize) < bb_i.len() {
                let w = if frac.abs() < 1.0e-4 {
                    taps[ti]
                } else {
                    rrc(((m as f64) - frac) / samples_per_sym)
                };
                acc_i += bb_i[idx as usize] * w;
                acc_q += bb_q[idx as usize] * w;
            }
        }
        (acc_i, acc_q)
    };

    // 3. Find optimal symbol sampling phase (0..8 candidates across 1 symbol period)
    // by maximizing 180-degree reversal energy during Segment 3
    let num_phases = 8usize;
    let mut best_offset = 0.0_f64;
    let mut best_rev_score = -1.0_f64;

    for p in 0..num_phases {
        let offset = (p as f64) * samples_per_sym / (num_phases as f64);
        let mut pos = offset + (half_taps as f64);
        let mut prev: Option<(f64, f64)> = None;
        let mut score = 0.0_f64;
        let mut count = 0usize;
        while pos + (half_taps as f64) < samples.len() as f64 && count < 400 {
            let cur = mf_at(pos);
            if let Some((pi, pq)) = prev {
                let dot = pi * cur.0 + pq * cur.1;
                if dot < 0.0 {
                    score += -dot;
                }
            }
            prev = Some(cur);
            pos += samples_per_sym;
            count += 1;
        }
        if score > best_rev_score {
            best_rev_score = score;
            best_offset = offset;
        }
    }

    let mut sym_iq: Vec<(f64, f64)> = Vec::new();
    let mut pos = best_offset;
    while pos < samples.len() as f64 {
        sym_iq.push(mf_at(pos));
        pos += samples_per_sym;
    }

    if sym_iq.len() < 80 {
        return Vec::new();
    }

    // 4. Find Segment 3 (180° phase reversals) and Segment 4 start using the known 24-bit PRBS
    let mut expected_seg4 = Vec::with_capacity(24);
    {
        let mut s = Scrambler::new(0x3C);
        for _ in 0..24 {
            expected_seg4.push(s.scramble(1));
        }
    }

    let mut seg3_end = None;
    let mut seg3_len = 0usize;
    let mut consecutive_revs = 0usize;
    for k in 1..sym_iq.len() {
        let (ip, qp) = sym_iq[k - 1];
        let (ic, qc) = sym_iq[k];
        let mag = (ip * ip + qp * qp) * (ic * ic + qc * qc);
        if mag < 1.0e12 {
            consecutive_revs = 0;
            continue;
        }
        let dtheta = (ip * qc - qp * ic).atan2(ip * ic + qp * qc).rem_euclid(2.0 * PI);
        if (dtheta - PI).abs() < 0.75 {
            consecutive_revs += 1;
        } else {
            if consecutive_revs >= 10 {
                seg3_end = Some(k);
                seg3_len = consecutive_revs;
                break;
            }
            consecutive_revs = 0;
        }
    }

    let Some(approx_seg4) = seg3_end else {
        return Vec::new();
    };

    let seg4_syms = if seg3_len >= 30 { 1074 } else { 58 };
    let search_lo = approx_seg4.saturating_sub(6).max(1);
    let search_hi = (approx_seg4 + 4).min(sym_iq.len().saturating_sub(25));
    let mut seg4_start = approx_seg4;
    let mut best_matches = 0usize;

    for cand in search_lo..=search_hi {
        let mut matches = 0usize;
        for (j, &exp_bit) in expected_seg4.iter().enumerate() {
            let k = cand + j;
            let (ip, qp) = sym_iq[k - 1];
            let (ic, qc) = sym_iq[k];
            let dtheta = (ip * qc - qp * ic).atan2(ip * ic + qp * qc).rem_euclid(2.0 * PI);
            let is_pi = (dtheta - PI).abs() < (PI / 2.0);
            if (is_pi && exp_bit == 1) || (!is_pi && exp_bit == 0) {
                matches += 1;
            }
        }
        if matches > best_matches {
            best_matches = matches;
            seg4_start = cand;
        }
    }

    let seg5_start = seg4_start + seg4_syms;
    let payload_start = seg5_start + 8;
    if payload_start >= sym_iq.len() {
        return Vec::new();
    }

    // 5. Synchronize descrambler across end of Segment 4 + Segment 5, then collect payload bits
    let sync_start = seg5_start.saturating_sub(16).max(1);
    let mut descrambler = Scrambler::new(0x00);
    let mut bits: Vec<u8> = Vec::new();

    for k in sync_start..sym_iq.len() {
        let (ip, qp) = sym_iq[k - 1];
        let (ic, qc) = sym_iq[k];
        if (ic * ic + qc * qc) < 1.0e6 {
            break;
        }
        let dtheta = (ip * qc - qp * ic).atan2(ip * ic + qp * qc);
        if k < seg5_start {
            // Segment 4 clocks 1 bit per symbol
            let s = if (dtheta.rem_euclid(2.0 * PI) - PI).abs() < (PI / 2.0) {
                1
            } else {
                0
            };
            let _ = descrambler.descramble(s);
        } else {
            let (s0, s1) = phase_step_to_dibit(dtheta);
            let b0 = descrambler.descramble(s0);
            let b1 = descrambler.descramble(s1);
            if k >= payload_start {
                bits.push(b0);
                bits.push(b1);
            }
        }
    }

    let mut out = Vec::with_capacity(bits.len() / 8);
    for chunk in bits.chunks_exact(8) {
        let mut byte = 0u8;
        for (idx, &b) in chunk.iter().enumerate() {
            byte |= (b & 1) << (7 - idx);
        }
        out.push(byte);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fax::rtp::{ulaw_decode, ulaw_encode};
    use crate::fax::t4::{decode_t4_1d, encode_t4_1d};
    use crate::fax::{FAX_PAGE_WIDTH, FaxPage};

    #[test]
    fn itu_v27ter_seg4_initial_7_bits() {
        // ITU-T V.27ter §2.5.1.1 Note: initial 7 bits of Segment 4 must be 0, 1, 1, 1, 0, 1, 1
        let mut s = Scrambler::new(0x3C);
        let seq: Vec<u8> = (0..7).map(|_| s.scramble(1)).collect();
        assert_eq!(seq, vec![0, 1, 1, 1, 0, 1, 1]);
    }

    #[test]
    fn roundtrip_v27_long_and_short_through_ulaw() {
        let mut page = FaxPage::new_white(FAX_PAGE_WIDTH, 20);
        for x in 100..600 {
            page.set_pixel(x, 10, true);
        }
        let t4 = encode_t4_1d(&page);

        for pcm in [modulate_v27_2400_long(&t4), modulate_v27_2400_short(&t4)] {
            let ulaw_pcm: Vec<i16> = pcm.into_iter().map(|s| ulaw_decode(ulaw_encode(s))).collect();
            let demod_t4 = demodulate_v27_2400(&ulaw_pcm);
            let decoded_page = decode_t4_1d(&demod_t4);
            assert_eq!(decoded_page.data, page.data);
        }
    }
}
