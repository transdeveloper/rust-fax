use crate::fax::{FAX_PAGE_WIDTH, FaxPage};

/// (code_bits, bit_len, run_length)
type HuffmanEntry = (u16, u8, u16);

// ITU-T T.4 Table 1/T.4 - White terminating codes (0..=63)
const WHITE_TERM: [HuffmanEntry; 64] = [
    (0b00110101, 8, 0),
    (0b000111, 6, 1),
    (0b0111, 4, 2),
    (0b1000, 4, 3),
    (0b1011, 4, 4),
    (0b1100, 4, 5),
    (0b1110, 4, 6),
    (0b1111, 4, 7),
    (0b10011, 5, 8),
    (0b10100, 5, 9),
    (0b00111, 5, 10),
    (0b01000, 5, 11),
    (0b001000, 6, 12),
    (0b000011, 6, 13),
    (0b110100, 6, 14),
    (0b110101, 6, 15),
    (0b101010, 6, 16),
    (0b101011, 6, 17),
    (0b0100111, 7, 18),
    (0b0001100, 7, 19),
    (0b0001000, 7, 20),
    (0b0010111, 7, 21),
    (0b0000011, 7, 22),
    (0b0000100, 7, 23),
    (0b0101000, 7, 24),
    (0b0101011, 7, 25),
    (0b0010011, 7, 26),
    (0b0100100, 7, 27),
    (0b0011000, 7, 28),
    (0b00000010, 8, 29),
    (0b00000011, 8, 30),
    (0b00011010, 8, 31),
    (0b00011011, 8, 32),
    (0b00010010, 8, 33),
    (0b00010011, 8, 34),
    (0b00010100, 8, 35),
    (0b00010101, 8, 36),
    (0b00010110, 8, 37),
    (0b00010111, 8, 38),
    (0b00101000, 8, 39),
    (0b00101001, 8, 40),
    (0b00101010, 8, 41),
    (0b00101011, 8, 42),
    (0b00101100, 8, 43),
    (0b00101101, 8, 44),
    (0b00000100, 8, 45),
    (0b00000101, 8, 46),
    (0b00001010, 8, 47),
    (0b00001011, 8, 48),
    (0b01010010, 8, 49),
    (0b01010011, 8, 50),
    (0b01010100, 8, 51),
    (0b01010101, 8, 52),
    (0b00100100, 8, 53),
    (0b00100101, 8, 54),
    (0b01011000, 8, 55),
    (0b01011001, 8, 56),
    (0b01011010, 8, 57),
    (0b01011011, 8, 58),
    (0b01001010, 8, 59),
    (0b01001011, 8, 60),
    (0b00110010, 8, 61),
    (0b00110011, 8, 62),
    (0b00110100, 8, 63),
];

// ITU-T T.4 White make-up codes (64..=1728, plus extended 1792..=2560)
const WHITE_MAKEUP: [HuffmanEntry; 40] = [
    (0b11011, 5, 64),
    (0b10010, 5, 128),
    (0b010111, 6, 192),
    (0b0110111, 7, 256),
    (0b00110110, 8, 320),
    (0b00110111, 8, 384),
    (0b01100100, 8, 448),
    (0b01100101, 8, 512),
    (0b01101000, 8, 576),
    (0b01100111, 8, 640),
    (0b011001100, 9, 704),
    (0b011001101, 9, 768),
    (0b011010010, 9, 832),
    (0b011010011, 9, 896),
    (0b011010100, 9, 960),
    (0b011010101, 9, 1024),
    (0b011010110, 9, 1088),
    (0b011010111, 9, 1152),
    (0b011011000, 9, 1216),
    (0b011011001, 9, 1280),
    (0b011011010, 9, 1344),
    (0b011011011, 9, 1408),
    (0b010011000, 9, 1472),
    (0b010011001, 9, 1536),
    (0b010011010, 9, 1600),
    (0b011000, 6, 1664),
    (0b010011011, 9, 1728),
    (0b00000001000, 11, 1792),
    (0b00000001100, 11, 1856),
    (0b00000001101, 11, 1920),
    (0b000000010010, 12, 1984),
    (0b000000010011, 12, 2048),
    (0b000000010100, 12, 2112),
    (0b000000010101, 12, 2176),
    (0b000000010110, 12, 2240),
    (0b000000010111, 12, 2304),
    (0b000000011100, 12, 2368),
    (0b000000011101, 12, 2432),
    (0b000000011110, 12, 2496),
    (0b000000011111, 12, 2560),
];

// ITU-T T.4 Black terminating codes (0..=63)
const BLACK_TERM: [HuffmanEntry; 64] = [
    (0b0000110111, 10, 0),
    (0b010, 3, 1),
    (0b11, 2, 2),
    (0b10, 2, 3),
    (0b011, 3, 4),
    (0b0011, 4, 5),
    (0b0010, 4, 6),
    (0b00011, 5, 7),
    (0b000101, 6, 8),
    (0b000100, 6, 9),
    (0b0000100, 7, 10),
    (0b0000101, 7, 11),
    (0b0000111, 7, 12),
    (0b00000100, 8, 13),
    (0b00000111, 8, 14),
    (0b000011000, 9, 15),
    (0b0000010111, 10, 16),
    (0b0000011000, 10, 17),
    (0b0000001000, 10, 18),
    (0b00001100111, 11, 19),
    (0b00001101000, 11, 20),
    (0b00001101100, 11, 21),
    (0b00000110111, 11, 22),
    (0b00000101000, 11, 23),
    (0b00000010111, 11, 24),
    (0b00000011000, 11, 25),
    (0b000011001010, 12, 26),
    (0b000011001011, 12, 27),
    (0b000011001100, 12, 28),
    (0b000011001101, 12, 29),
    (0b000001101000, 12, 30),
    (0b000001101001, 12, 31),
    (0b000001101010, 12, 32),
    (0b000001101011, 12, 33),
    (0b000011010010, 12, 34),
    (0b000011010011, 12, 35),
    (0b000011010100, 12, 36),
    (0b000011010101, 12, 37),
    (0b000011010110, 12, 38),
    (0b000011010111, 12, 39),
    (0b000001101100, 12, 40),
    (0b000001101101, 12, 41),
    (0b000011011010, 12, 42),
    (0b000011011011, 12, 43),
    (0b000001010100, 12, 44),
    (0b000001010101, 12, 45),
    (0b000001010110, 12, 46),
    (0b000001010111, 12, 47),
    (0b000001100100, 12, 48),
    (0b000001100101, 12, 49),
    (0b000001010010, 12, 50),
    (0b000001010011, 12, 51),
    (0b000000100100, 12, 52),
    (0b000000110111, 12, 53),
    (0b000000111000, 12, 54),
    (0b000000100111, 12, 55),
    (0b000000101000, 12, 56),
    (0b000001011000, 12, 57),
    (0b000001011001, 12, 58),
    (0b000000101011, 12, 59),
    (0b000000101100, 12, 60),
    (0b000001011010, 12, 61),
    (0b000001100110, 12, 62),
    (0b000001100111, 12, 63),
];

// ITU-T T.4 Black make-up codes (64..=1728, plus extended 1792..=2560)
const BLACK_MAKEUP: [HuffmanEntry; 40] = [
    (0b0000001111, 10, 64),
    (0b000011001000, 12, 128),
    (0b000011001001, 12, 192),
    (0b000001011011, 12, 256),
    (0b000000110011, 12, 320),
    (0b000000110100, 12, 384),
    (0b000000110101, 12, 448),
    (0b0000001101100, 13, 512),
    (0b0000001101101, 13, 576),
    (0b0000001001010, 13, 640),
    (0b0000001001011, 13, 704),
    (0b0000001001100, 13, 768),
    (0b0000001001101, 13, 832),
    (0b0000001110010, 13, 896),
    (0b0000001110011, 13, 960),
    (0b0000001110100, 13, 1024),
    (0b0000001110101, 13, 1088),
    (0b0000001110110, 13, 1152),
    (0b0000001110111, 13, 1216),
    (0b0000001010010, 13, 1280),
    (0b0000001010011, 13, 1344),
    (0b0000001010100, 13, 1408),
    (0b0000001010101, 13, 1472),
    (0b0000001011010, 13, 1536),
    (0b0000001011011, 13, 1600),
    (0b0000001100100, 13, 1664),
    (0b0000001100101, 13, 1728),
    (0b00000001000, 11, 1792),
    (0b00000001100, 11, 1856),
    (0b00000001101, 11, 1920),
    (0b000000010010, 12, 1984),
    (0b000000010011, 12, 2048),
    (0b000000010100, 12, 2112),
    (0b000000010101, 12, 2176),
    (0b000000010110, 12, 2240),
    (0b000000010111, 12, 2304),
    (0b000000011100, 12, 2368),
    (0b000000011101, 12, 2432),
    (0b000000011110, 12, 2496),
    (0b000000011111, 12, 2560),
];

struct BitWriter {
    buf: Vec<u8>,
    cur: u8,
    bits: u8,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            cur: 0,
            bits: 0,
        }
    }

    fn write_bits(&mut self, code: u16, len: u8) {
        for i in (0..len).rev() {
            let bit = ((code >> i) & 1) as u8;
            self.cur = (self.cur << 1) | bit;
            self.bits += 1;
            if self.bits == 8 {
                self.buf.push(self.cur);
                self.cur = 0;
                self.bits = 0;
            }
        }
    }

    fn total_bits(&self) -> usize {
        self.buf.len() * 8 + (self.bits as usize)
    }

    fn write_zero_bits(&mut self, count: usize) {
        for _ in 0..count {
            self.write_bits(0, 1);
        }
    }

    fn write_eol(&mut self) {
        self.write_bits(0b0000_0000_0001, 12);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.cur <<= 8 - self.bits;
            self.buf.push(self.cur);
        }
        self.buf
    }
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_pos: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_pos: 0,
        }
    }

    fn next_bit(&mut self) -> Option<u8> {
        if self.byte_pos >= self.data.len() {
            return None;
        }
        let bit = (self.data[self.byte_pos] >> (7 - self.bit_pos)) & 1;
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
        Some(bit)
    }
}

fn write_run(w: &mut BitWriter, mut len: usize, is_black: bool) {
    let makeup = if is_black { &BLACK_MAKEUP } else { &WHITE_MAKEUP };
    let term = if is_black { &BLACK_TERM } else { &WHITE_TERM };

    while len >= 64 {
        let idx = ((len / 64) - 1).min(makeup.len() - 1);
        let (code, bit_len, run) = makeup[idx];
        w.write_bits(code, bit_len);
        len -= run as usize;
    }

    let (code, bit_len, _) = term[len];
    w.write_bits(code, bit_len);
}

/// Encode a 1-bit `FaxPage` into an ITU-T T.4 Group 3 1D Modified Huffman bitstream.
pub fn encode_t4_1d(page: &FaxPage) -> Vec<u8> {
    let mut w = BitWriter::new();
    // Initial EOL
    w.write_eol();

    for y in 0..page.height {
        let line_start_bits = w.total_bits();
        let mut x = 0usize;
        let mut is_black = false; // Every T.4 scanline starts with a white run (possibly length 0)

        while x < page.width {
            let mut run = 0usize;
            while x < page.width && page.get_pixel(x, y) == is_black {
                run += 1;
                x += 1;
            }
            write_run(&mut w, run, is_black);
            is_black = !is_black;
        }
        // ITU-T T.4 §4.1.2: pad scanline with fill 0-bits before EOL to >= 48 bits (20ms @ 2400bps)
        let coded_bits = w.total_bits() - line_start_bits;
        if coded_bits + 12 < 48 {
            w.write_zero_bits(48 - (coded_bits + 12));
        }
        w.write_eol();
    }

    // RTC: 6 consecutive EOLs (we already wrote 1 at the end of the last line)
    for _ in 0..5 {
        w.write_eol();
    }

    w.finish()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    Eol,
    Run { len: u16, is_makeup: bool },
}

fn match_code(code: u16, bit_len: u8, is_black: bool) -> Option<Token> {
    if bit_len == 12 && code == 1 {
        return Some(Token::Eol);
    }
    let (term, makeup) = if is_black {
        (&BLACK_TERM, &BLACK_MAKEUP)
    } else {
        (&WHITE_TERM, &WHITE_MAKEUP)
    };

    for &(c, l, r) in term {
        if l == bit_len && c == code {
            return Some(Token::Run {
                len: r,
                is_makeup: false,
            });
        }
    }
    for &(c, l, r) in makeup {
        if l == bit_len && c == code {
            return Some(Token::Run {
                len: r,
                is_makeup: true,
            });
        }
    }
    None
}

/// Decode an ITU-T T.4 Group 3 1D Modified Huffman bitstream into a `FaxPage`.
pub fn decode_t4_1d(encoded: &[u8]) -> FaxPage {
    let mut reader = BitReader::new(encoded);
    let mut rows: Vec<Vec<u8>> = Vec::new();
    let row_bytes = FAX_PAGE_WIDTH.div_ceil(8);

    // Synchronize to first EOL
    let mut zeros = 0u32;
    while let Some(b) = reader.next_bit() {
        if b == 0 {
            zeros += 1;
        } else {
            if zeros >= 11 {
                break;
            }
            zeros = 0;
        }
    }

    let mut current_row = vec![0u8; row_bytes];
    let mut x = 0usize;
    let mut is_black = false;
    let mut consecutive_eols = 0usize;
    let mut code: u16 = 0;
    let mut bit_len: u8 = 0;

    while let Some(b) = reader.next_bit() {
        code = (code << 1) | (b as u16);
        bit_len += 1;

        // Fill zero-bits before EOL: keep bit_len clamped at 11 while all bits seen so far are 0
        if code == 0 && bit_len > 11 {
            bit_len = 11;
            continue;
        }

        if bit_len > 13 {
            // Lost sync: skip until next EOL
            let mut z = 0u32;
            while let Some(nb) = reader.next_bit() {
                if nb == 0 {
                    z += 1;
                } else if z >= 11 {
                    break;
                } else {
                    z = 0;
                }
            }
            if x > 0 {
                rows.push(current_row);
                current_row = vec![0u8; row_bytes];
            }
            x = 0;
            is_black = false;
            code = 0;
            bit_len = 0;
            continue;
        }

        // Handle EOL with >11 leading zeros (fill bits before EOL)
        if bit_len >= 12 && code == 1 {
            if x > 0 {
                rows.push(current_row);
                current_row = vec![0u8; row_bytes];
                consecutive_eols = 0;
            } else {
                consecutive_eols += 1;
                if consecutive_eols >= 5 {
                    break; // RTC reached
                }
            }
            x = 0;
            is_black = false;
            code = 0;
            bit_len = 0;
            continue;
        }

        if let Some(tok) = match_code(code, bit_len, is_black) {
            code = 0;
            bit_len = 0;
            match tok {
                Token::Eol => {
                    if x > 0 {
                        rows.push(current_row);
                        current_row = vec![0u8; row_bytes];
                        consecutive_eols = 0;
                    } else {
                        consecutive_eols += 1;
                        if consecutive_eols >= 5 {
                            break;
                        }
                    }
                    x = 0;
                    is_black = false;
                }
                Token::Run { len, is_makeup } => {
                    consecutive_eols = 0;
                    let run_len = len as usize;
                    if is_black {
                        for px in x..(x + run_len).min(FAX_PAGE_WIDTH) {
                            current_row[px / 8] |= 0x80 >> (px % 8);
                        }
                    }
                    x = (x + run_len).min(FAX_PAGE_WIDTH);
                    if !is_makeup {
                        is_black = !is_black;
                    }
                }
            }
        }
    }

    if x > 0 {
        rows.push(current_row);
    }

    let height = rows.len().max(1);
    let mut data = Vec::with_capacity(height * row_bytes);
    if rows.is_empty() {
        data.resize(row_bytes, 0);
    } else {
        for r in rows {
            data.extend_from_slice(&r);
        }
    }

    FaxPage {
        width: FAX_PAGE_WIDTH,
        height,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_t4_page() {
        let mut page = FaxPage::new_white(FAX_PAGE_WIDTH, 40);
        // Row 0..10: white
        // Row 10..20: black bar from x=100..500
        for y in 10..20 {
            for x in 100..500 {
                page.set_pixel(x, y, true);
            }
        }
        // Row 20..30: checkerboard
        for y in 20..30 {
            for x in (0..FAX_PAGE_WIDTH).step_by(4) {
                page.set_pixel(x, y, true);
                page.set_pixel(x + 1, y, true);
            }
        }
        // Row 30..40: full black line on row 35
        for x in 0..FAX_PAGE_WIDTH {
            page.set_pixel(x, 35, true);
        }

        let encoded = encode_t4_1d(&page);
        let decoded = decode_t4_1d(&encoded);
        assert_eq!(decoded.width, page.width);
        assert_eq!(decoded.height, page.height);
        assert_eq!(decoded.data, page.data);
    }
}
