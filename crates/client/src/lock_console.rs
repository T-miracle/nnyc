//! In-memory Windows console pictures and the installed native host component.
mod viewport;
pub(crate) mod host;

use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::ImageDecoder;
use std::{io::Cursor, sync::Arc};

const MAX_FULL: usize = 600 * 1024;
const MAX_PATCH: usize = 192 * 1024;
const MAX_PATCH_PIXELS: u32 = 128 * 1024;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Patch {
    pub base: u64,
    pub x: u32,
    pub y: u32,
    pub png: String,
}

pub use desk_windows::console::Input;

/// Only in-memory pixels reach the viewer. The complete struct is excluded from
/// inspect, session reports and the on-disk device profile.
#[derive(PartialEq, Eq)]
pub struct Picture {
    pub image: Arc<gpui_kit::RenderImage>,
    pub serial: u64,
    pub width: u32,
    pub height: u32,
    pub geometry: Option<FrameGeometry>,
    legacy_area: Option<viewport::Viewport>,
}
impl Picture {
    pub fn decode(
        data: &str,
        serial: u64,
        legacy_screens: Option<&[serde_json::Value]>,
    ) -> Result<Self> {
        ensure!(
            data.len() <= MAX_FULL.div_ceil(3) * 4,
            "锁屏预览过大"
        );
        let jpeg = STANDARD.decode(data)?;
        ensure!(jpeg.len() <= MAX_FULL, "锁屏预览过大");
        let decoder = image::codecs::jpeg::JpegDecoder::new(Cursor::new(&jpeg))?;
        let (width, height) = decoder.dimensions();
        ensure!(
            width > 0
                && height > 0
                && width.max(height) <= 1920
                && width.min(height) <= 1200,
            "锁屏预览尺寸无效"
        );
        let source = image::DynamicImage::from_decoder(decoder)?;
        let legacy_area = legacy_screens
            .and_then(|screens| viewport::Viewport::legacy(screens, (width, height)))
            .filter(|a| *a != viewport::Viewport::full(a.frame));
        let mut bgra = match legacy_area {
            Some(area) => {
                let crop = area.scaled((width, height));
                source
                    .crop_imm(crop.x, crop.y, crop.width, crop.height)
                    .into_rgba8()
            }
            None => source.into_rgba8(),
        };
        let (width, height) = bgra.dimensions();
        for pixel in bgra.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        let image = Arc::new(gpui_kit::RenderImage::new([image::Frame::new(bgra)]));
        Ok(Self {
            image,
            serial,
            width,
            height,
            geometry: None,
            legacy_area,
        })
    }

    pub fn with_patch(&self, patch: &Patch, serial: u64, geometry: FrameGeometry) -> Result<Self> {
        ensure!(
            self.serial == patch.base
                && self.serial.checked_add(1) == Some(serial)
                && self.geometry == Some(geometry)
                && self.legacy_area.is_none(),
            "锁屏局部更新已过期"
        );
        ensure!(
            patch.png.len() <= MAX_PATCH.div_ceil(3) * 4,
            "锁屏局部更新过大"
        );
        let bytes = STANDARD.decode(&patch.png)?;
        ensure!(bytes.len() <= MAX_PATCH, "锁屏局部更新过大");
        let decoder = image::codecs::png::PngDecoder::new(Cursor::new(&bytes))?;
        let (w, h) = decoder.dimensions();
        ensure!(
            w > 0
                && h > 0
                && u64::from(w) * u64::from(h) <= u64::from(MAX_PATCH_PIXELS)
                && patch.x.checked_add(w).is_some_and(|end| end <= self.width)
                && patch.y.checked_add(h).is_some_and(|end| end <= self.height)
                && decoder.color_type() == image::ColorType::Rgb8,
            "锁屏局部区域无效"
        );
        let source = image::DynamicImage::from_decoder(decoder)?.into_rgb8();
        let mut pixels = self.image.as_bytes(0).context("锁屏基准画面无效")?.to_vec();
        for (row, src) in source.rows().enumerate() {
            let start = ((patch.y as usize + row) * self.width as usize + patch.x as usize) * 4;
            for (dst, pixel) in pixels[start..start + w as usize * 4]
                .chunks_exact_mut(4)
                .zip(src)
            {
                let [r, g, b] = pixel.0;
                dst.copy_from_slice(&[b, g, r, 255]);
            }
        }
        let bgra = image::RgbaImage::from_raw(self.width, self.height, pixels)
            .context("锁屏基准画面尺寸无效")?;
        Ok(Self {
            image: Arc::new(gpui_kit::RenderImage::new([image::Frame::new(bgra)])),
            width: self.width,
            height: self.height,
            serial,
            geometry: Some(geometry),
            legacy_area: None,
        })
    }

    pub fn map_input(&self, input: Input) -> Input {
        if let (Some(area), Input::Click { x, y }) = (self.legacy_area, input) {
            let (x, y) = area.legacy_click(x, y);
            Input::Click { x, y }
        } else {
            input
        }
    }

    pub fn same_coordinates(&self, other: &Self) -> bool {
        (self.width, self.height, self.legacy_area, self.geometry)
            == (other.width, other.height, other.legacy_area, other.geometry)
    }
}

/// Only these screen dimensions and the layout identifier are eligible for diagnostics.
#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct FrameGeometry {
    pub id: uuid::Uuid,
    pub canvas: [u32; 2],
    pub monitor: [u32; 4],
}
