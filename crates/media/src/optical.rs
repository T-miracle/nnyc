//! Test-only optical readback. Only 48 marker cell centers are inspected; no pixels
//! or thumbnails leave the receiver. A serial is accepted only with magic + inversion.
use anyhow::{Context, Result, ensure};
use gst::prelude::*;
use gst_video::prelude::*;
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

    /// Probe decoded GRAY8 before its headless sink. Emit serial changes with local receive time.
    pub fn attach(self, pad: &gst::Pad) {
        let last = AtomicU32::new(u32::MAX);
        pad.add_probe(gst::PadProbeType::BUFFER, move |pad, probe| {
            let sample = || -> Option<(u16, u32, u32)> {
                let caps = pad.current_caps()?;
                let info = gst_video::VideoInfo::from_caps(&caps).ok()?;
                let frame =
                    gst_video::VideoFrameRef::from_buffer_ref_readable(probe.buffer()?, &info)
                        .ok()?;
                let w = frame.width();
                let h = frame.height();
                let stride = usize::try_from(*frame.plane_stride().first()?).ok()?;
                Some((self.decode(frame.plane_data(0).ok()?, stride, w, h)?, w, h))
            };
            if let Some((serial, w, h)) = sample()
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
            gst::PadProbeReturn::Ok
        });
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

    /// Encode several known fixture images and inspect decoded pixels with the same
    /// sampler used by a live worker. This test can run while the console is locked.
    #[test]
    fn marker_survives_h264_rtp_and_hardware_readback() {
        gst::init().unwrap();
        let hardware = gst::ElementFactory::find("nvd3d11h264enc").is_some();
        let enc = if hardware {
            "d3d11upload ! nvd3d11h264enc tune=ultra-low-latency"
        } else {
            "x264enc tune=zerolatency"
        };
        let dec = if hardware {
            "d3d11h264dec ! d3d11download"
        } else {
            "avdec_h264"
        };
        let desc = format!(
            "appsrc name=src format=time caps=\"video/x-raw,format=GRAY8,width=480,height=128,framerate=30/1\" \
            ! videoconvert ! video/x-raw,format=NV12 ! {enc} ! h264parse ! rtph264pay pt=96 config-interval=-1 \
            ! rtph264depay ! h264parse ! {dec} ! videoconvert ! video/x-raw,format=GRAY8 ! appsink name=sink sync=false"
        );
        let pipeline = gst::parse::launch(&desc)
            .unwrap()
            .downcast::<gst::Pipeline>()
            .unwrap();
        let src = pipeline.by_name("src").unwrap();
        let sink = pipeline.by_name("sink").unwrap();
        let m = Marker {
            x: 16,
            y: 16,
            cell: 16,
            source_width: 480,
            source_height: 128,
        };
        pipeline.set_state(gst::State::Playing).unwrap();
        let reference = [17u16, 293, 4096, 65530];
        for (index, serial) in reference.iter().enumerate() {
            let bits = (0xcbu32 << 16) | *serial as u32;
            let mut image = vec![100u8; 480 * 128];
            for col in 0..24 {
                let light = bits & (1 << (23 - col)) != 0;
                for y in 0..32 {
                    let row = (16 + y) * 480 + 16 + col * 16;
                    image[row..row + 16].fill(if light == (y < 16) { 255 } else { 0 });
                }
            }
            let mut buffer = gst::Buffer::from_mut_slice(image);
            let frame = buffer.get_mut().unwrap();
            frame.set_pts(gst::ClockTime::from_nseconds(index as u64 * 33_333_333));
            frame.set_duration(gst::ClockTime::from_nseconds(33_333_333));
            assert_eq!(
                src.emit_by_name::<gst::FlowReturn>("push-buffer", &[&buffer]),
                gst::FlowReturn::Ok
            );
        }
        assert_eq!(
            src.emit_by_name::<gst::FlowReturn>("end-of-stream", &[]),
            gst::FlowReturn::Ok
        );
        let mut received = Vec::new();
        while let Some(sample) = sink.emit_by_name::<Option<gst::Sample>>(
            "try-pull-sample",
            &[&gst::ClockTime::from_seconds(3)],
        ) {
            let info = gst_video::VideoInfo::from_caps(sample.caps().unwrap()).unwrap();
            let frame =
                gst_video::VideoFrameRef::from_buffer_ref_readable(sample.buffer().unwrap(), &info)
                    .unwrap();
            received.push(
                m.decode(
                    frame.plane_data(0).unwrap(),
                    frame.plane_stride()[0] as usize,
                    frame.width(),
                    frame.height(),
                )
                .unwrap(),
            );
        }
        pipeline.set_state(gst::State::Null).unwrap();
        assert_eq!(received, reference);
    }
}
