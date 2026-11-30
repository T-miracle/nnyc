//! Test-only optical readback. Only 48 marker cell centers are inspected; no pixels
//! or thumbnails leave the receiver. A serial is accepted only with magic + inversion.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use std::{
    sync::atomic::{AtomicU32, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Physical coordinates relative to the selected capture monitor (independent of GUI DPI).
#[derive(Deserialize)]
pub struct Marker {
    x: u32,
    y: u32,
    cell: u32,
    source_width: u32,
    source_height: u32,
}
impl Marker {
    /// The fixture supplies a single explicit sampling region before viewer startup.
    pub fn configured() -> Result<Option<Self>> {
        let Some(raw) = std::env::var_os("DESK_MEDIA_OPTICAL_MARKER") else {
            return Ok(None);
        };
        let m: Self = serde_json::from_str(raw.to_str().context("Invalid marker geometry text")?)?;
        ensure!(
            m.cell >= 2
                && m.cell <= 4096
                && (m.x as u64 + 24 * m.cell as u64) <= m.source_width as u64
                && (m.y as u64 + 2 * m.cell as u64) <= m.source_height as u64,
            "Marker is outside capture bounds"
        );
        Ok(Some(m))
    }

    /// Sample only the two rows of known cells. Reject ambiguous/compression-damaged readings.
    fn decode(&self, plane: &[u8], stride: usize, w: u32, h: u32) -> Option<u16> {
        let read = |col: u32, row: u32| -> Option<u32> {
            let x = ((self.x as u64 + col as u64 * self.cell as u64 + (self.cell / 2) as u64)
                * w as u64
                / self.source_width as u64) as usize;
            let y = ((self.y as u64 + row as u64 * self.cell as u64 + (self.cell / 2) as u64)
                * h as u64
                / self.source_height as u64) as usize;
            match *plane.get(y.checked_mul(stride)?.checked_add(x)?)? {
                0..=72 => Some(0),
                184..=255 => Some(1),
                _ => None,
            }
        };
        let mut value = 0u32;
        for col in 0..24 {
            let top = read(col, 0)?;
            if read(col, 1)? == top {
                return None;
            }
            value = (value << 1) | top;
        }
        (value >> 16 == 0xcb).then_some(value as u16)
    }

    pub fn inspect(&self, plane: &[u8], stride: usize, w: u32, h: u32, last: &AtomicU32) {
        if let Some(serial) = self.decode(plane, stride, w, h)
            && last.swap(serial.into(), Ordering::Relaxed) != serial as u32
        {
            let ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            crate::emit(
                json!({"type":"optical","serial":serial,"unix_ms":ms,"width":w,"height":h}),
            );
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_scaled_marker_and_rejects_one_invalid_complement() {
        let marker = Marker {
            x: 16,
            y: 16,
            cell: 16,
            source_width: 480,
            source_height: 64,
        };
        let mut image = vec![100u8; 240 * 32];
        let word = 0xcb4e29u32;
        for c in 0..24 {
            let value = if word & (1 << (23 - c)) == 0 { 16 } else { 234 };
            image[12 * 240 + 12 + 8 * c] = value;
            image[20 * 240 + 12 + 8 * c] = 250 - value;
        }
        assert_eq!(marker.decode(&image, 240, 240, 32), Some(0x4e29));
        image[20 * 240 + 12] = image[12 * 240 + 12];
        assert_eq!(marker.decode(&image, 240, 240, 32), None);
    }
}
