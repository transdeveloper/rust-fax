/// T.38 UDPTL and IFP (Internet Facsimile Protocol) packet codec.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum T30Indicator {
    NoSignal = 0,
    Cng = 1,
    Ced = 2,
    V21Preamble = 3,
    V27_2400Training = 4,
    V27_4800Training = 5,
    V29_7200Training = 6,
    V29_9600Training = 7,
    V17_7200ShortTraining = 8,
    V17_7200LongTraining = 9,
    V17_9600ShortTraining = 10,
    V17_9600LongTraining = 11,
    V17_12000ShortTraining = 12,
    V17_12000LongTraining = 13,
    V17_14400ShortTraining = 14,
    V17_14400LongTraining = 15,
}

impl T30Indicator {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::NoSignal),
            1 => Some(Self::Cng),
            2 => Some(Self::Ced),
            3 => Some(Self::V21Preamble),
            4 => Some(Self::V27_2400Training),
            5 => Some(Self::V27_4800Training),
            6 => Some(Self::V29_7200Training),
            7 => Some(Self::V29_9600Training),
            8 => Some(Self::V17_7200ShortTraining),
            9 => Some(Self::V17_7200LongTraining),
            10 => Some(Self::V17_9600ShortTraining),
            11 => Some(Self::V17_9600LongTraining),
            12 => Some(Self::V17_12000ShortTraining),
            13 => Some(Self::V17_12000LongTraining),
            14 => Some(Self::V17_14400ShortTraining),
            15 => Some(Self::V17_14400LongTraining),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum T30DataRate {
    V21 = 0,
    V27_2400 = 1,
    V27_4800 = 2,
    V29_7200 = 3,
    V29_9600 = 4,
    V17_7200 = 5,
    V17_9600 = 6,
    V17_12000 = 7,
    V17_14400 = 8,
    V8 = 9,
    V34PriRate = 10,
    V34CcRate = 11,
}

impl T30DataRate {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::V21),
            1 => Some(Self::V27_2400),
            2 => Some(Self::V27_4800),
            3 => Some(Self::V29_7200),
            4 => Some(Self::V29_9600),
            5 => Some(Self::V17_7200),
            6 => Some(Self::V17_9600),
            7 => Some(Self::V17_12000),
            8 => Some(Self::V17_14400),
            9 => Some(Self::V8),
            10 => Some(Self::V34PriRate),
            11 => Some(Self::V34CcRate),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FieldType {
    HdlcData = 0,
    HdlcSigEnd = 1,
    HdlcFcsOk = 2,
    HdlcFcsBad = 3,
    HdlcFcsOkSigEnd = 4,
    HdlcFcsBadSigEnd = 5,
    T4NonEcmData = 6,
    T4NonEcmSigEnd = 7,
}

impl FieldType {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::HdlcData),
            1 => Some(Self::HdlcSigEnd),
            2 => Some(Self::HdlcFcsOk),
            3 => Some(Self::HdlcFcsBad),
            4 => Some(Self::HdlcFcsOkSigEnd),
            5 => Some(Self::HdlcFcsBadSigEnd),
            6 => Some(Self::T4NonEcmData),
            7 => Some(Self::T4NonEcmSigEnd),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataField {
    pub field_type: FieldType,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IfpPacket {
    T30Indicator(T30Indicator),
    T30Data {
        rate: T30DataRate,
        fields: Vec<DataField>,
    },
}

impl IfpPacket {
    /// Encode IFP packet using ASN.1 Basic Aligned PER (ITU-T T.38).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            IfpPacket::T30Indicator(ind) => {
                // Type-of-msg choice: 0 = t30-indicator (extension bit 0, choice bit 0)
                // Indicator index (0..15) in bits 5..2
                let b0 = ((*ind as u8) & 0x0F) << 2;
                out.push(b0);
            }
            IfpPacket::T30Data { rate, fields } => {
                // Choice bit 1 (0x40), rate (0..8) in bits 5..2
                let b0 = 0x40 | (((*rate as u8) & 0x0F) << 2);
                out.push(b0);
                // Number of data fields (length determinant, < 128)
                out.push(fields.len() as u8);
                for field in fields {
                    // Extension bit 0, field_type (0..7) in bits 6..4, optional data bit in bit 3
                    let has_data = !field.data.is_empty();
                    let mut fb = ((field.field_type as u8) & 0x07) << 4;
                    if has_data {
                        fb |= 0x08;
                    }
                    out.push(fb);
                    if has_data {
                        encode_per_len(&mut out, field.data.len());
                        out.extend_from_slice(&field.data);
                    }
                }
            }
        }
        out
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.is_empty() {
            return None;
        }
        let b0 = data[0];
        let is_data = (b0 & 0x40) != 0;
        let code = (b0 >> 2) & 0x0F;

        if !is_data {
            let ind = T30Indicator::from_u8(code)?;
            Some(IfpPacket::T30Indicator(ind))
        } else {
            let rate = T30DataRate::from_u8(code)?;
            if data.len() < 2 {
                return None;
            }
            let count = data[1] as usize;
            let mut pos = 2usize;
            let mut fields = Vec::with_capacity(count);
            for _ in 0..count {
                if pos >= data.len() {
                    break;
                }
                let fb = data[pos];
                pos += 1;
                let ft = FieldType::from_u8((fb >> 4) & 0x07)?;
                let has_data = (fb & 0x08) != 0;
                let payload = if has_data {
                    let (len, consumed) = decode_per_len(&data[pos..])?;
                    pos += consumed;
                    if pos + len > data.len() {
                        return None;
                    }
                    let slice = data[pos..pos + len].to_vec();
                    pos += len;
                    slice
                } else {
                    Vec::new()
                };
                fields.push(DataField {
                    field_type: ft,
                    data: payload,
                });
            }
            Some(IfpPacket::T30Data { rate, fields })
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UdptlPacket {
    pub seq_number: u16,
    pub primary_ifp: Vec<u8>,
    pub secondary_ifps: Vec<Vec<u8>>,
}

impl UdptlPacket {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.primary_ifp.len());
        out.extend_from_slice(&self.seq_number.to_be_bytes());
        encode_per_len(&mut out, self.primary_ifp.len());
        out.extend_from_slice(&self.primary_ifp);

        // Error recovery: 0x00 = secondary-ifp-packets
        out.push(0x00);
        out.push(self.secondary_ifps.len() as u8);
        for sec in &self.secondary_ifps {
            encode_per_len(&mut out, sec.len());
            out.extend_from_slice(sec);
        }
        out
    }

    pub fn decode(data: &[u8]) -> Option<Self> {
        if data.len() < 3 {
            return None;
        }
        let seq_number = u16::from_be_bytes([data[0], data[1]]);
        let mut pos = 2usize;

        let (primary_len, consumed) = decode_per_len(&data[pos..])?;
        pos += consumed;
        if pos + primary_len > data.len() {
            return None;
        }
        let primary_ifp = data[pos..pos + primary_len].to_vec();
        pos += primary_len;

        let mut secondary_ifps = Vec::new();
        if pos + 1 < data.len() {
            let recovery_type = data[pos];
            pos += 1;
            if (recovery_type & 0x80) == 0 && pos < data.len() {
                let sec_count = data[pos] as usize;
                pos += 1;
                for _ in 0..sec_count {
                    if pos >= data.len() {
                        break;
                    }
                    let Some((slen, c)) = decode_per_len(&data[pos..]) else {
                        break;
                    };
                    pos += c;
                    if pos + slen > data.len() {
                        break;
                    }
                    secondary_ifps.push(data[pos..pos + slen].to_vec());
                    pos += slen;
                }
            }
        }

        Some(Self {
            seq_number,
            primary_ifp,
            secondary_ifps,
        })
    }
}

fn encode_per_len(out: &mut Vec<u8>, len: usize) {
    if len < 128 {
        out.push(len as u8);
    } else {
        let hi = 0x80 | ((len >> 8) as u8 & 0x3F);
        let lo = (len & 0xFF) as u8;
        out.push(hi);
        out.push(lo);
    }
}

fn decode_per_len(data: &[u8]) -> Option<(usize, usize)> {
    let first = *data.first()?;
    if (first & 0x80) == 0 {
        Some((first as usize, 1))
    } else {
        let second = *data.get(1)?;
        let len = (((first & 0x3F) as usize) << 8) | (second as usize);
        Some((len, 2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_udptl_and_ifp() {
        let ifp = IfpPacket::T30Data {
            rate: T30DataRate::V17_14400,
            fields: vec![DataField {
                field_type: FieldType::T4NonEcmData,
                data: vec![0xAA; 200],
            }],
        };
        let encoded_ifp = ifp.encode();
        let pkt = UdptlPacket {
            seq_number: 42,
            primary_ifp: encoded_ifp.clone(),
            secondary_ifps: vec![IfpPacket::T30Indicator(T30Indicator::Ced).encode()],
        };
        let wire = pkt.encode();
        let decoded_pkt = UdptlPacket::decode(&wire).unwrap();
        assert_eq!(decoded_pkt.seq_number, 42);
        assert_eq!(decoded_pkt.secondary_ifps.len(), 1);
        let decoded_ifp = IfpPacket::decode(&decoded_pkt.primary_ifp).unwrap();
        assert_eq!(decoded_ifp, ifp);
    }
}
