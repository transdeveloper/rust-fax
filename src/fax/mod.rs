pub mod rtp;
pub mod t30;
pub mod t38;
pub mod t4;
pub mod v21;
pub mod v27;

use tokio::sync::mpsc;

/// Progress update emitted during fax transmission or reception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressUpdate {
    pub percent: u8,
    pub stage: String,
    pub eta_secs: Option<u64>,
}

/// Lightweight non-blocking progress reporter.
#[derive(Clone, Default)]
pub struct ProgressTx(Option<mpsc::UnboundedSender<ProgressUpdate>>);

impl ProgressTx {
    pub fn new(tx: mpsc::UnboundedSender<ProgressUpdate>) -> Self {
        Self(Some(tx))
    }

    pub fn noop() -> Self {
        Self(None)
    }

    pub fn report(&self, percent: u8, stage: impl Into<String>) {
        self.report_with_eta(percent, stage, None);
    }

    pub fn report_with_eta(&self, percent: u8, stage: impl Into<String>, eta_secs: Option<u64>) {
        if let Some(ref tx) = self.0 {
            let _ = tx.send(ProgressUpdate {
                percent: percent.min(100),
                stage: stage.into(),
                eta_secs,
            });
        }
    }
}

/// Standard T.4 Group 3 fax page width (204 dpi A4 = 1728 pixels).
pub const FAX_PAGE_WIDTH: usize = 1728;

/// A 1-bit monochrome fax page (MSB-first packed bits: 1 = black, 0 = white).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaxPage {
    pub width: usize,
    pub height: usize,
    /// Row-major packed bits, `(width + 7) / 8` bytes per row.
    /// Bit 7 (0x80) of byte 0 is the leftmost pixel. `1` = black, `0` = white.
    pub data: Vec<u8>,
}

impl FaxPage {
    pub fn new_white(width: usize, height: usize) -> Self {
        let row_bytes = width.div_ceil(8);
        Self {
            width,
            height,
            data: vec![0u8; row_bytes * height],
        }
    }

    pub fn row_bytes(&self) -> usize {
        self.width.div_ceil(8)
    }

    pub fn get_pixel(&self, x: usize, y: usize) -> bool {
        if x >= self.width || y >= self.height {
            return false;
        }
        let byte_idx = y * self.row_bytes() + (x / 8);
        let bit_mask = 0x80 >> (x % 8);
        (self.data[byte_idx] & bit_mask) != 0
    }

    pub fn set_pixel(&mut self, x: usize, y: usize, black: bool) {
        if x >= self.width || y >= self.height {
            return;
        }
        let byte_idx = y * self.row_bytes() + (x / 8);
        let bit_mask = 0x80 >> (x % 8);
        if black {
            self.data[byte_idx] |= bit_mask;
        } else {
            self.data[byte_idx] &= !bit_mask;
        }
    }
}
