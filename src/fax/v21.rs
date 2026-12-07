use crate::fax::t30::HdlcFrame;
use std::f64::consts::PI;

const SAMPLE_RATE: f64 = 8000.0;
const BAUD: f64 = 300.0;
const FREQ_MARK_1: f64 = 1650.0;
const FREQ_SPACE_0: f64 = 1850.0;

/// Modulate V.21 Channel 2 (300 bps FSK) HDLC frames into 8 kHz PCM samples.
pub fn modulate_v21_hdlc(frames: &[HdlcFrame]) -> Vec<i16> {
    let mut bits: Vec<u8> = Vec::new();
    // ~1.0 second of 0x7E preamble flags (37 bytes)
    for _ in 0..37 {
        for b in 0..8 {
            bits.push((0x7E >> b) & 1);
        }
    }

    for frame in frames {
        for b in 0..8 {
            bits.push((0x7E >> b) & 1);
        }
        let mut ones = 0u8;
        for &byte in &frame.encode() {
            for b in 0..8 {
                let bit = (byte >> b) & 1;
                bits.push(bit);
                if bit == 1 {
                    ones += 1;
                    if ones == 5 {
                        bits.push(0);
                        ones = 0;
                    }
                } else {
                    ones = 0;
                }
            }
        }
        for b in 0..8 {
            bits.push((0x7E >> b) & 1);
        }
    }

    let samples_per_bit = SAMPLE_RATE / BAUD;
    let total_samples = (bits.len() as f64 * samples_per_bit) as usize;
    let mut out = Vec::with_capacity(total_samples);
    let mut phase = 0.0_f64;
    for i in 0..total_samples {
        let bit_idx = ((i as f64) / samples_per_bit) as usize;
        let bit = bits.get(bit_idx).copied().unwrap_or(1);
        let freq = if bit == 1 { FREQ_MARK_1 } else { FREQ_SPACE_0 };
        phase += 2.0 * PI * freq / SAMPLE_RATE;
        if phase > 2.0 * PI {
            phase -= 2.0 * PI;
        }
        out.push((phase.sin() * 10000.0) as i16);
    }
    out
}

/// Streaming V.21 Channel 2 (300 bps FSK) + HDLC demodulator with bit-transition clock recovery.
pub struct V21Demodulator {
    sample_buf: Vec<f64>,
    // Clock recovery state (phase in samples within [0, bit_len))
    baud_phase: f64,
    prev_sign: bool,
    // HDLC deframer state
    shift_reg: u8,
    in_frame: bool,
    ones_count: u8,
    cur_byte: u8,
    cur_bits: u8,
    frame_bytes: Vec<u8>,
}

impl Default for V21Demodulator {
    fn default() -> Self {
        Self::new()
    }
}

impl V21Demodulator {
    pub fn new() -> Self {
        Self {
            sample_buf: Vec::new(),
            baud_phase: 0.0,
            prev_sign: true,
            shift_reg: 0,
            in_frame: false,
            ones_count: 0,
            cur_byte: 0,
            cur_bits: 0,
            frame_bytes: Vec::new(),
        }
    }

    pub fn push_samples(&mut self, samples: &[i16]) -> Vec<HdlcFrame> {
        for &s in samples {
            self.sample_buf.push(s as f64);
        }

        let mut frames = Vec::new();
        let bit_len = SAMPLE_RATE / BAUD; // 26.6667 samples
        let win = 26usize;
        let mut idx = 0usize;

        while idx + win <= self.sample_buf.len() {
            let slice = &self.sample_buf[idx..idx + win];
            let p_mark = goertzel_power(slice, FREQ_MARK_1);
            let p_space = goertzel_power(slice, FREQ_SPACE_0);
            let energy = p_mark + p_space;
            let sign = p_mark >= p_space;

            if energy > 2.0e6 {
                // On a mark/space transition (bit boundary), phase-lock baud_phase toward 0.0
                // and sample at the bit center (bit_len * 0.5).
                if sign != self.prev_sign {
                    let mut err = -self.baud_phase;
                    if err < -bit_len * 0.5 {
                        err += bit_len;
                    }
                    self.baud_phase += err * 0.25;
                }
                self.prev_sign = sign;

                let prev_phase = self.baud_phase;
                self.baud_phase += 1.0;
                if prev_phase < bit_len * 0.5 && self.baud_phase >= bit_len * 0.5 {
                    let bit = if sign { 1u8 } else { 0u8 };
                    if let Some(frame) = self.push_bit(bit) {
                        frames.push(frame);
                    }
                }
                if self.baud_phase >= bit_len {
                    self.baud_phase -= bit_len;
                }
            } else {
                self.in_frame = false;
                self.frame_bytes.clear();
                self.baud_phase = 0.0;
            }

            idx += 1;
        }

        if idx > 0 {
            self.sample_buf.drain(..idx);
        }

        frames
    }

    fn push_bit(&mut self, bit: u8) -> Option<HdlcFrame> {
        self.shift_reg = (self.shift_reg >> 1) | (bit << 7);

        // Flag 0x7E (01111110)
        if self.shift_reg == 0x7E {
            let mut out = None;
            if self.in_frame && self.frame_bytes.len() >= 5 {
                out = HdlcFrame::decode_with_fcs(&self.frame_bytes);
                if out.is_none() {
                    tracing::warn!(
                        "V.21 HDLC frame rejected (bad FCS/addr): len={} bytes={:02X?}",
                        self.frame_bytes.len(),
                        self.frame_bytes
                    );
                }
            }
            self.in_frame = true;
            self.ones_count = 0;
            self.cur_byte = 0;
            self.cur_bits = 0;
            self.frame_bytes.clear();
            return out;
        }

        if !self.in_frame {
            return None;
        }

        // Abort (7+ consecutive 1s)
        if (self.shift_reg & 0xFE) == 0xFE {
            self.in_frame = false;
            self.frame_bytes.clear();
            return None;
        }

        if bit == 1 {
            self.ones_count += 1;
            if self.ones_count >= 7 {
                self.in_frame = false;
                self.frame_bytes.clear();
                return None;
            }
        } else {
            if self.ones_count == 5 {
                // Stuffed zero: discard
                self.ones_count = 0;
                return None;
            }
            self.ones_count = 0;
        }

        self.cur_byte |= bit << self.cur_bits;
        self.cur_bits += 1;
        if self.cur_bits == 8 {
            self.frame_bytes.push(self.cur_byte);
            self.cur_byte = 0;
            self.cur_bits = 0;
        }
        None
    }
}

fn goertzel_power(samples: &[f64], target_freq: f64) -> f64 {
    let omega = 2.0 * PI * target_freq / SAMPLE_RATE;
    let coeff = 2.0 * omega.cos();
    let mut s1 = 0.0;
    let mut s2 = 0.0;
    for &x in samples {
        let s0 = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    s1 * s1 + s2 * s2 - coeff * s1 * s2
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fax::t30::fcf;

    #[test]
    fn roundtrip_v21_hdlc_frames() {
        let csi = HdlcFrame::station_id(fcf::CSI, "TEST-FAX");
        let dis = HdlcFrame::new(fcf::DIS, true, vec![0x00, 0x77, 0x1F]);
        let mut pcm = vec![0i16; 11]; // Arbitrary 11-sample phase offset!
        pcm.extend_from_slice(&modulate_v21_hdlc(&[csi, dis]));

        let mut demod = V21Demodulator::new();
        let decoded = demod.push_samples(&pcm);
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded[0].fcf, fcf::CSI);
        assert_eq!(decoded[0].parse_station_id(), "TEST-FAX");
        assert_eq!(decoded[1].fcf, fcf::DIS);
        assert_eq!(decoded[1].fif, vec![0x00, 0x77, 0x1F]);
    }
}
