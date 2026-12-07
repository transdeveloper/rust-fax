use crate::fax::{FAX_PAGE_WIDTH, FaxPage};
use flate2::read::ZlibDecoder;
use image::imageops::FilterType;
use std::io::Read;

/// Load an uploaded document (PNG, JPEG, PDF, or plain text) into 1728px-wide 1-bit fax pages.
pub fn load_fax_pages(filename: &str, data: &[u8]) -> anyhow::Result<Vec<FaxPage>> {
    let lower = filename.to_ascii_lowercase();
    if data.starts_with(b"%PDF-") || lower.ends_with(".pdf") {
        return load_pdf_pages(data);
    }
    if lower.ends_with(".png")
        || lower.ends_with(".jpg")
        || lower.ends_with(".jpeg")
        || data.starts_with(&[0x89, b'P', b'N', b'G'])
        || data.starts_with(&[0xFF, 0xD8, 0xFF])
    {
        return load_image_page(data);
    }

    // Fallback: treat as UTF-8 text
    let text = std::str::from_utf8(data)
        .map_err(|_| anyhow::anyhow!("unsupported file format (expected PNG, JPEG, PDF, or UTF-8 text)"))?;
    Ok(render_text_pages(text))
}

fn load_image_page(data: &[u8]) -> anyhow::Result<Vec<FaxPage>> {
    let img = image::load_from_memory(data)?;
    let (w, h) = (img.width().max(1), img.height().max(1));
    let target_w = FAX_PAGE_WIDTH as u32;
    let target_h = ((h as u64 * target_w as u64) / w as u64).max(1) as u32;

    let resized = img.resize_exact(target_w, target_h, FilterType::Lanczos3);
    let gray = resized.to_luma8();

    let mut page = FaxPage::new_white(FAX_PAGE_WIDTH, target_h as usize);
    for y in 0..target_h {
        for x in 0..target_w {
            let luma = gray.get_pixel(x, y).0[0];
            if luma < 140 {
                page.set_pixel(x as usize, y as usize, true);
            }
        }
    }
    Ok(vec![page])
}

/// Extract embedded raster images (FlateDecode 1-bit/8-bit or DCTDecode JPEG) or text from a PDF.
fn load_pdf_pages(data: &[u8]) -> anyhow::Result<Vec<FaxPage>> {
    let mut pages = Vec::new();
    let mut pos = 0usize;

    while let Some(stream_rel) = find_bytes(&data[pos..], b"stream") {
        let stream_kw = pos + stream_rel;
        let dict_start = data[..stream_kw]
            .windows(2)
            .rposition(|w| w == b"<<")
            .unwrap_or(0);
        let dict_str = String::from_utf8_lossy(&data[dict_start..stream_kw]);

        let mut body_start = stream_kw + 6;
        if data.get(body_start) == Some(&b'\r') {
            body_start += 1;
        }
        if data.get(body_start) == Some(&b'\n') {
            body_start += 1;
        }

        let Some(end_rel) = find_bytes(&data[body_start..], b"endstream") else {
            break;
        };
        let mut body_end = body_start + end_rel;
        while body_end > body_start
            && (data[body_end - 1] == b'\n' || data[body_end - 1] == b'\r')
        {
            body_end -= 1;
        }
        let stream_bytes = &data[body_start..body_end];
        pos = body_start + end_rel + 9;

        if dict_str.contains("/Subtype /Image") {
            let width = parse_pdf_int(&dict_str, "/Width").unwrap_or(0);
            let height = parse_pdf_int(&dict_str, "/Height").unwrap_or(0);
            let bpc = parse_pdf_int(&dict_str, "/BitsPerComponent").unwrap_or(8);

            if dict_str.contains("/DCTDecode") {
                if let Ok(mut imgs) = load_image_page(stream_bytes) {
                    pages.append(&mut imgs);
                }
            } else if width > 0 && height > 0 && dict_str.contains("/FlateDecode") {
                let mut dec = ZlibDecoder::new(stream_bytes);
                let mut raw = Vec::new();
                if dec.read_to_end(&mut raw).is_ok() {
                    if bpc == 1 {
                        let expected_row = width.div_ceil(8);
                        if raw.len() >= expected_row * height {
                            let invert = dict_str.contains("/Decode [1 0]");
                            let mut page = FaxPage::new_white(FAX_PAGE_WIDTH, height);
                            for y in 0..height {
                                for x in 0..width.min(FAX_PAGE_WIDTH) {
                                    let bit = (raw[y * expected_row + (x / 8)] >> (7 - (x % 8))) & 1;
                                    let is_black = if invert { bit == 1 } else { bit == 0 };
                                    if is_black {
                                        page.set_pixel(x, y, true);
                                    }
                                }
                            }
                            pages.push(page);
                        }
                    } else if bpc == 8 && raw.len() >= width * height {
                        let mut page = FaxPage::new_white(FAX_PAGE_WIDTH, height);
                        for y in 0..height {
                            for x in 0..width.min(FAX_PAGE_WIDTH) {
                                if raw[y * width + x] < 140 {
                                    page.set_pixel(x, y, true);
                                }
                            }
                        }
                        pages.push(page);
                    }
                }
            }
        }
    }

    if !pages.is_empty() {
        return Ok(pages);
    }

    // Fallback: extract simple PDF text operators `(text) Tj` if no raster images were found
    let extracted = extract_pdf_text(data);
    if !extracted.trim().is_empty() {
        return Ok(render_text_pages(&extracted));
    }

    anyhow::bail!(
        "Could not extract raster images or plain text from this PDF; please upload a PNG, JPEG, or plain text file"
    )
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_pdf_int(dict: &str, key: &str) -> Option<usize> {
    let idx = dict.find(key)?;
    let rest = dict[idx + key.len()..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn extract_pdf_text(data: &[u8]) -> String {
    let text = String::from_utf8_lossy(data);
    let mut out = String::new();
    let mut in_paren = false;
    let mut escape = false;
    for ch in text.chars() {
        if in_paren {
            if escape {
                out.push(ch);
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == ')' {
                in_paren = false;
                out.push(' ');
            } else {
                out.push(ch);
            }
        } else if ch == '(' {
            in_paren = true;
        }
    }
    out
}

/// Render plain text onto standard 1728px-wide A4-proportioned (2200px tall) 1-bit fax pages.
pub fn render_text_pages(text: &str) -> Vec<FaxPage> {
    const PAGE_HEIGHT: usize = 2200;
    const MARGIN_X: usize = 80;
    const MARGIN_Y: usize = 100;
    const SCALE: usize = 4; // 5x7 glyph -> 20x28 px
    const CHAR_W: usize = 6 * SCALE; // 24 px advance
    const LINE_H: usize = 10 * SCALE; // 40 px line height
    const MAX_COLS: usize = (FAX_PAGE_WIDTH - 2 * MARGIN_X) / CHAR_W;
    const MAX_ROWS: usize = (PAGE_HEIGHT - 2 * MARGIN_Y) / LINE_H;

    // Wrap lines
    let mut wrapped: Vec<String> = Vec::new();
    for raw_line in text.lines() {
        if raw_line.is_empty() {
            wrapped.push(String::new());
            continue;
        }
        let mut cur = String::new();
        for ch in raw_line.chars() {
            if cur.chars().count() >= MAX_COLS {
                wrapped.push(cur);
                cur = String::new();
            }
            cur.push(ch);
        }
        wrapped.push(cur);
    }
    if wrapped.is_empty() {
        wrapped.push(String::new());
    }

    let mut pages = Vec::new();
    for chunk in wrapped.chunks(MAX_ROWS) {
        let mut page = FaxPage::new_white(FAX_PAGE_WIDTH, PAGE_HEIGHT);
        for (row_idx, line) in chunk.iter().enumerate() {
            let y0 = MARGIN_Y + row_idx * LINE_H;
            for (col_idx, ch) in line.chars().enumerate() {
                let x0 = MARGIN_X + col_idx * CHAR_W;
                draw_char(&mut page, x0, y0, ch, SCALE);
            }
        }
        pages.push(page);
    }
    pages
}

fn draw_char(page: &mut FaxPage, x0: usize, y0: usize, ch: char, scale: usize) {
    let glyph = glyph_5x7(ch);
    for (row, &bits) in glyph.iter().enumerate() {
        for col in 0..5 {
            if (bits & (1 << (4 - col))) != 0 {
                for dy in 0..scale {
                    for dx in 0..scale {
                        page.set_pixel(x0 + col * scale + dx, y0 + row * scale + dy, true);
                    }
                }
            }
        }
    }
}

/// Minimal crisp 5x7 bitmap font for printable ASCII.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x08],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        ';' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x04, 0x08],
        '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
        '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        '/' => [0x01, 0x02, 0x02, 0x04, 0x08, 0x08, 0x10],
        '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
        _ => [0x1F, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1F],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::writer::pages_to_pdf;

    #[test]
    fn text_to_pdf_to_pages_roundtrip() {
        let pages = render_text_pages("HELLO RUST FAX\nLINE 2");
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0].width, FAX_PAGE_WIDTH);
        assert_eq!(pages[0].height, 2200);

        let pdf = pages_to_pdf(&pages).unwrap();
        let reloaded = load_fax_pages("test.pdf", &pdf).unwrap();
        assert_eq!(reloaded.len(), 1);
        assert_eq!(reloaded[0].data, pages[0].data);
    }
}
