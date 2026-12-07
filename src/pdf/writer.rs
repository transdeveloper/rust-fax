use crate::fax::FaxPage;
use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::io::Write;

/// Render one or more 1-bit `FaxPage`s into a valid PDF 1.4 byte vector.
pub fn pages_to_pdf(pages: &[FaxPage]) -> anyhow::Result<Vec<u8>> {
    if pages.is_empty() {
        anyhow::bail!("cannot create PDF from 0 pages");
    }

    // Object IDs:
    // 1 = Catalog
    // 2 = Pages
    // For each page i (0..N):
    //   3 + 3*i     = Page object
    //   3 + 3*i + 1 = Content stream
    //   3 + 3*i + 2 = Image XObject
    let total_objects = 2 + pages.len() * 3;
    let mut offsets: Vec<usize> = vec![0; total_objects + 1];
    let mut out: Vec<u8> = Vec::new();

    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    // 1: Catalog
    offsets[1] = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // 2: Pages
    offsets[2] = out.len();
    let kids: Vec<String> = (0..pages.len()).map(|i| format!("{} 0 R", 3 + 3 * i)).collect();
    let pages_dict = format!(
        "2 0 obj\n<< /Type /Pages /Kids [{}] /Count {} >>\nendobj\n",
        kids.join(" "),
        pages.len()
    );
    out.extend_from_slice(pages_dict.as_bytes());

    // A4 page size in PDF points (72 dpi)
    let a4_w = 595.28_f64;
    let a4_h = 841.89_f64;

    for (i, page) in pages.iter().enumerate() {
        let page_id = 3 + 3 * i;
        let content_id = page_id + 1;
        let image_id = page_id + 2;

        // Fit image onto A4 preserving aspect ratio
        let img_w = page.width.max(1) as f64;
        let img_h = page.height.max(1) as f64;
        let scale = (a4_w / img_w).min(a4_h / img_h);
        let draw_w = img_w * scale;
        let draw_h = img_h * scale;
        let offset_x = (a4_w - draw_w) / 2.0;
        let offset_y = a4_h - draw_h; // top-aligned

        // Page object
        offsets[page_id] = out.len();
        let page_obj = format!(
            "{page_id} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {a4_w:.2} {a4_h:.2}] /Resources << /XObject << /Im0 {image_id} 0 R >> >> /Contents {content_id} 0 R >>\nendobj\n"
        );
        out.extend_from_slice(page_obj.as_bytes());

        // Content stream
        let content_stream = format!(
            "q\n{draw_w:.2} 0 0 {draw_h:.2} {offset_x:.2} {offset_y:.2} cm\n/Im0 Do\nQ\n"
        );
        offsets[content_id] = out.len();
        let content_header = format!(
            "{content_id} 0 obj\n<< /Length {} >>\nstream\n",
            content_stream.len()
        );
        out.extend_from_slice(content_header.as_bytes());
        out.extend_from_slice(content_stream.as_bytes());
        out.extend_from_slice(b"\nendstream\nendobj\n");

        // Compressed 1-bit image XObject
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&page.data)?;
        let compressed = encoder.finish()?;

        offsets[image_id] = out.len();
        // /Decode [1 0] maps 1 -> 0.0 (black) and 0 -> 1.0 (white) in DeviceGray
        let img_header = format!(
            "{image_id} 0 obj\n<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace /DeviceGray /BitsPerComponent 1 /Decode [1 0] /Filter /FlateDecode /Length {} >>\nstream\n",
            page.width,
            page.height,
            compressed.len()
        );
        out.extend_from_slice(img_header.as_bytes());
        out.extend_from_slice(&compressed);
        out.extend_from_slice(b"\nendstream\nendobj\n");
    }

    // Cross-reference table
    let xref_offset = out.len();
    let xref_header = format!("xref\n0 {}\n0000000000 65535 f \n", total_objects + 1);
    out.extend_from_slice(xref_header.as_bytes());
    for off in offsets.iter().skip(1) {
        let entry = format!("{off:010} 00000 n \n");
        out.extend_from_slice(entry.as_bytes());
    }

    let trailer = format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
        total_objects + 1
    );
    out.extend_from_slice(trailer.as_bytes());

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fax::FAX_PAGE_WIDTH;

    #[test]
    fn generates_valid_pdf_structure() {
        let mut p = FaxPage::new_white(FAX_PAGE_WIDTH, 100);
        for x in 100..500 {
            p.set_pixel(x, 50, true);
        }
        let pdf = pages_to_pdf(&[p]).unwrap();
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.starts_with("%PDF-1.4"));
        assert!(text.contains("/Type /Catalog"));
        assert!(text.contains("/Subtype /Image"));
        assert!(text.ends_with("%%EOF\n"));
    }
}
