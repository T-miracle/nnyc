//! Owners of the small native FFmpeg/D3D11 ABI. Borrowed AVPacket/AVFrame memory
//! is consumed before submitting another unit to that codec.
use crate::desktop_capture::{Frame, Pixels};
use anyhow::{Result, bail, ensure};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr::{self, NonNull},
    slice,
};
use windows::core::Interface;

mod continuity;
pub(crate) const PICTURE_STAMP_SDP: &str = "a=x-deskstream-picture-crc:1";

unsafe extern "C" {
    fn desk_encoder_new(
        name: *const c_char,
        w: i32,
        h: i32,
        fps: i32,
        kbps: i32,
        texture: *mut c_void,
    ) -> *mut c_void;
    fn desk_encoder_free(codec: *mut c_void);
    fn desk_encoder_open_error(stage: *mut i32) -> i32;
    fn desk_encoder_readback_bytes(codec: *mut c_void) -> u64;
    fn desk_encoder_conversion_error(codec: *mut c_void) -> i32;
    fn desk_encoder_stages(codec: *mut c_void, out: *mut EncodeStages);
    fn desk_encoder_rate(codec: *mut c_void, kbps: i32);
    fn desk_encoder_packet_pts(codec: *mut c_void) -> i64;
    fn desk_encode(
        codec: *mut c_void,
        pixels: *const u8,
        texture: *mut c_void,
        sw: i32,
        sh: i32,
        key: bool,
        data: *mut *const u8,
        size: *mut i32,
        idr: *mut i32,
    ) -> i32;
    fn desk_decoder_new(hw: i32, hwnd: usize) -> *mut c_void;
    fn desk_decoder_free(codec: *mut c_void);
    fn desk_decoder_bind_window(codec: *mut c_void, hwnd: usize);
    fn desk_decoder_flush(codec: *mut c_void);
    fn desk_decode(
        codec: *mut c_void,
        data: *const u8,
        len: i32,
        w: *mut i32,
        h: *mut i32,
        hw: *mut i32,
    ) -> i32;
    fn desk_present(codec: *mut c_void) -> i32;
    fn desk_refresh_surface(codec: *mut c_void) -> i32;
    #[cfg(test)]
    fn desk_test_viewport(codec: *mut c_void, w: *mut u32, h: *mut u32);
    #[cfg(test)]
    fn desk_test_render_row(codec: *mut c_void, w: i32, h: i32, row: i32, output: *mut u8, bytes: i32) -> i32;
    fn desk_frame_tag(codec: *mut c_void, uuid: *const u8, out: *mut u8, size: usize) -> i32;
    #[cfg(any(test, feature = "optical-check"))]
    fn desk_luma(codec: *mut c_void, plane: *mut *const u8, pitch: *mut i32) -> i32;
}
pub const ENCODERS: &[&CStr] = &[c"h264_nvenc", c"h264_qsv", c"h264_amf", c"libopenh264"];

pub struct Encoder {
    raw: NonNull<c_void>,
    sequence: u32,
}
/// Last native submission's wall times. Readback is included in preparation;
/// GPU-only and CPU-pixel inputs report zero readback time.
#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct EncodeStages {
    pub prepare_ms: f64,
    pub readback_ms: f64,
    pub submit_ms: f64,
    pub receive_ms: f64,
}
/// Native codec errors retained as numeric diagnostics; input pixels are never logged.
#[derive(Debug)]
pub struct EncodeFailure(pub i32);
impl std::fmt::Display for EncodeFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "H.264 encoder returned {:#x}", self.0)
    }
}
impl std::error::Error for EncodeFailure {}
// An owned context has one caller at a time. A freshly opened replacement may
// move from the driver initialization thread to its capture thread.
unsafe impl Send for Encoder {}
impl Encoder {
    /// Numeric failure from this thread's latest constructor: allocation (1),
    /// D3D device (2), QSV import (3), pool allocation/init (4/5), codec open (6).
    pub fn last_open_failure() -> Option<(u8, i32)> {
        let mut stage = 0;
        let code = unsafe { desk_encoder_open_error(&mut stage) };
        (stage > 0).then_some((stage as u8, code))
    }
    pub fn set_live_rate(&mut self, kbps: u32) {
        unsafe { desk_encoder_rate(self.raw.as_ptr(), kbps as i32) }
    }
    /// Last input's GPU readback payload, excluding driver-specific row padding.
    pub fn readback_bytes(&self) -> u64 {
        unsafe { desk_encoder_readback_bytes(self.raw.as_ptr()) }
    }
    /// A video-processor failure disables NV12 readback for this device only.
    pub fn conversion_error(&self) -> Option<i32> {
        let code = unsafe { desk_encoder_conversion_error(self.raw.as_ptr()) };
        (code < 0).then_some(code)
    }
    pub fn stages(&self) -> EncodeStages {
        let mut stages = EncodeStages::default();
        unsafe { desk_encoder_stages(self.raw.as_ptr(), &mut stages) };
        stages
    }
    /// Original input PTS of the packet produced by the last successful encode.
    pub fn packet_pts(&self) -> i64 {
        unsafe { desk_encoder_packet_pts(self.raw.as_ptr()) }
    }

    pub fn new(
        name: &CStr,
        size: (i32, i32),
        fps: u32,
        kbps: u32,
        texture: *mut c_void,
    ) -> Option<Self> {
        NonNull::new(unsafe {
            desk_encoder_new(
                name.as_ptr(),
                size.0,
                size.1,
                fps as i32,
                kbps as i32,
                texture,
            )
        })
        .map(|raw| Self { raw, sequence: 0 })
    }
    pub fn encode(&mut self, frame: &Frame, key: bool) -> Result<Option<(Vec<u8>, bool)>> {
        let (data, texture) = match &frame.pixels {
            Pixels::Bgra(bytes) => (bytes.as_ptr(), ptr::null_mut()),
            Pixels::Dib(bitmap) => (bitmap.captured_pixels().as_ptr(), ptr::null_mut()),
            Pixels::Texture(t) => (ptr::null(), t.as_raw()),
        };
        let (mut packet, mut len, mut idr) = (ptr::null(), 0, 0);
        let rc = unsafe {
            desk_encode(
                self.raw.as_ptr(),
                data,
                texture,
                frame.width as i32,
                frame.height as i32,
                key,
                &mut packet,
                &mut len,
                &mut idr,
            )
        };
        if rc < 0 { return Err(EncodeFailure(rc).into()); }
        if rc == 0 {
            return Ok(None);
        }
        ensure!(!packet.is_null() && len > 0, "Empty encoder output");
        let bytes = unsafe { slice::from_raw_parts(packet, len as usize) };
        let mut unit = Vec::with_capacity(bytes.len() + 40);
        unit.extend_from_slice(bytes);
        continuity::stamp(&mut unit, self.sequence);
        self.sequence = self.sequence.wrapping_add(1);
        Ok(Some((unit, idr != 0)))
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe { desk_encoder_free(self.raw.as_ptr()) }
    }
}

#[derive(Debug)]
/// Rejected prediction chain with a fixed metadata-only category for diagnostics.
pub struct DamagedPicture(pub &'static str);

impl std::fmt::Display for DamagedPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "damaged H.264 picture: {}", self.0)
    }
}
impl std::error::Error for DamagedPicture {}

pub struct Decoder {
    raw: NonNull<c_void>,
    references: continuity::References,
    pub(super) decoded_key: bool,
}
// Ownership moves to one worker after the startup probe. No simultaneous FFmpeg or immediate-context calls.
unsafe impl Send for Decoder {}
impl Decoder {
    pub fn probe(software: bool, hwnd: usize) -> Result<(Self, &'static str)> {
        for hw in [true, false] {
            if software && hw {
                continue;
            }
            let Some(raw) = NonNull::new(unsafe { desk_decoder_new(i32::from(hw), hwnd) }) else {
                continue;
            };
            let mut decoder = Self {
                raw,
                references: Default::default(),
                decoded_key: false,
            };
            if let Ok(Some((64, 64, actual))) = decoder.decode(include_bytes!("probe.h264")) {
                decoder.flush();
                return Ok((
                    decoder,
                    if actual {
                        "d3d11va_h264"
                    } else {
                        "ffmpeg_h264"
                    },
                ));
            }
        }
        bail!("No H.264 decoder produced the probe picture")
    }
    pub fn bind_window(&mut self, hwnd: usize) {
        unsafe { desk_decoder_bind_window(self.raw.as_ptr(), hwnd) }
    }
    pub fn flush(&mut self) {
        self.references.reset();
        self.decoded_key = false;
        unsafe { desk_decoder_flush(self.raw.as_ptr()) }
    }
    pub fn decode(&mut self, data: &[u8]) -> Result<Option<(i32, i32, bool)>> {
        if let Err(error) = self.references.check(data) {
            self.flush();
            return Err(error.into());
        }
        let (mut w, mut h, mut hw) = (0, 0, 0);
        let rc = unsafe {
            desk_decode(
                self.raw.as_ptr(),
                data.as_ptr(),
                data.len().try_into()?,
                &mut w,
                &mut h,
                &mut hw,
            )
        };
        if rc == 2 {
            self.flush();
            return Err(DamagedPicture("decoder_corruption").into());
        }
        ensure!(rc >= 0, "H.264 decode error {rc:#x}");
        self.decoded_key = rc == 3;
        Ok((rc > 0).then_some((w, h, hw != 0)))
    }
    pub fn verified_picture(&self) -> bool {
        self.references.tagged()
    }
    pub fn require_picture_stamps(&mut self) {
        self.references.require_tag = true;
    }
    pub fn present(&mut self) -> Result<bool> {
        let rc = unsafe { desk_present(self.raw.as_ptr()) };
        ensure!(rc >= 0, "D3D11 present error {rc:#x}");
        Ok(rc != 0)
    }
    pub fn refresh_surface(&mut self) -> Result<()> {
        let rc = unsafe { desk_refresh_surface(self.raw.as_ptr()) };
        ensure!(rc >= 0, "D3D11 resize repaint error {rc:#x}");
        Ok(())
    }
    #[cfg(test)]
    pub fn viewport(&self) -> (u32, u32) {
        let (mut w, mut h) = (0, 0);
        unsafe { desk_test_viewport(self.raw.as_ptr(), &mut w, &mut h); }
        (w, h)
    }
    fn frame_tag<const N: usize>(&self, uuid: &[u8; 16]) -> Option<[u8; N]> {
        let mut data = [0; N];
        let found =
            unsafe { desk_frame_tag(self.raw.as_ptr(), uuid.as_ptr(), data.as_mut_ptr(), N) };
        (found != 0).then_some(data)
    }
    pub fn cursor_shape(&self) -> Option<crate::cursor_feedback::CursorShape> {
        let [code] = self.frame_tag(&crate::cursor_feedback::SEI_ID)?;
        crate::cursor_feedback::CursorShape::from_code(code)
    }
    pub fn display_epoch(&self) -> Option<u64> {
        let tag: [u8; 16] = self.frame_tag(&crate::cursor_feedback::DISPLAY_SEI)?;
        u64::from_str_radix(std::str::from_utf8(&tag).ok()?, 16).ok()
    }
    #[cfg(any(test, feature = "optical-check"))]
    pub fn luma(&mut self, w: usize, h: usize) -> Option<(&[u8], usize)> {
        let (mut plane, mut pitch) = (ptr::null(), 0);
        if unsafe { desk_luma(self.raw.as_ptr(), &mut plane, &mut pitch) } < 0 {
            return None;
        }
        let stride = usize::try_from(pitch).ok()?;
        if w > stride {
            return None;
        }
        let len = h.checked_sub(1)?.checked_mul(stride)?.checked_add(w)?;
        Some((unsafe { slice::from_raw_parts(plane, len) }, pitch as usize))
    }
}
impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { desk_decoder_free(self.raw.as_ptr()) }
    }
}

#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod tests {
    use super::*;
    unsafe extern "C" {
        fn desk_test_encoder_pending(codec: *mut c_void, pixels: *const u8, width: i32, height: i32) -> i32;
    }

    fn verify_stage_times(encoder: &Encoder, elapsed: std::time::Duration, readback: bool) {
        let stages = encoder.stages();
        for ms in [stages.prepare_ms, stages.readback_ms, stages.submit_ms, stages.receive_ms] {
            assert!(ms.is_finite() && ms >= 0., "invalid native timing: {stages:?}");
        }
        assert!(stages.prepare_ms > 0. && stages.submit_ms > 0. && stages.receive_ms > 0.);
        assert_eq!(stages.readback_ms > 0., readback, "wrong readback stage: {stages:?}");
        assert!(stages.readback_ms <= stages.prepare_ms);
        assert!(stages.prepare_ms + stages.submit_ms + stages.receive_ms <= elapsed.as_secs_f64() * 1000.,
            "stages must be per-call, without cumulative or overlapping totals: {stages:?}");
    }

    #[test]
    fn pending_codec_output_does_not_restart_or_lose_the_next_input() -> Result<()> {
        let mut encoder = Encoder::new(c"libopenh264", (320, 180), 30, 1500, ptr::null_mut())
            .ok_or_else(|| anyhow::anyhow!("software H.264 encoder unavailable"))?;
        let pixels = vec![92; 320 * 180 * 4];
        // A rate reset can make older output available before the next input.
        // Leave one real packet unread, then use the ordinary capture entry point.
        ensure!(unsafe { desk_test_encoder_pending(encoder.raw.as_ptr(), pixels.as_ptr(), 320, 180) } == 0);
        let source = Frame { width: 320, height: 180, pixels: Pixels::Bgra(pixels) };
        let (mut decoder, _) = Decoder::probe(true, 0)?;
        for pts in 0..4 {
            let began = std::time::Instant::now();
            let (packet, _) = encoder.encode(&source, true)?
                .ok_or_else(|| anyhow::anyhow!("lost buffered packet {pts}"))?;
            verify_stage_times(&encoder, began.elapsed(), false);
            assert_eq!(encoder.packet_pts(), pts, "an accepted input disappeared during backpressure");
            assert_eq!(decoder.decode(&packet)?, Some((320, 180, false)));
        }
        Ok(())
    }

    #[test]
    fn constructor_diagnostics_do_not_leak_into_a_successful_fallback() {
        assert!(Encoder::new(c"missing-deskstream-codec", (320, 180), 30, 1500, ptr::null_mut()).is_none());
        let (stage, code) = Encoder::last_open_failure().expect("constructor must retain its API failure");
        assert_eq!(stage, 1);
        assert!(code < 0);
        let fallback = Encoder::new(c"libopenh264", (320, 180), 30, 1500, ptr::null_mut());
        assert!(fallback.is_some());
        assert_eq!(Encoder::last_open_failure(), None);
    }
    const SDR_BARS: [[u8; 3]; 8] = [
        [0; 3],
        [32; 3],
        [128; 3],
        [224; 3],
        [255; 3],
        [255, 0, 0],
        [0, 255, 0],
        [0, 0, 255],
    ];

    fn rendered_bars(decoder: &Decoder, width: usize, height: usize, backend: &str) -> Result<()> {
        let mut rendered = vec![0u8; width * 4];
        ensure!(
            unsafe {
                desk_test_render_row(
                    decoder.raw.as_ptr(),
                    width as i32, height as i32, height as i32 / 2,
                    rendered.as_mut_ptr(),
                    rendered.len() as i32,
                )
            } == 0
        );
        let shown: Vec<_> = (0..SDR_BARS.len())
            .map(|i| {
                let pos = (2 * i + 1) * width / (2 * SDR_BARS.len()) * 4;
                [rendered[pos + 2], rendered[pos + 1], rendered[pos]]
            })
            .collect();
        let error = shown
            .iter()
            .flatten()
            .zip(SDR_BARS.iter().flatten())
            .map(|(got, want)| got.abs_diff(*want))
            .max()
            .unwrap();
        eprintln!("{backend} rendered RGB {shown:?}, max difference {error}/255");
        ensure!(error <= 4, "remote SDR swatches differ from local RGB");
        Ok(())
    }
    // A gray ramp alone cannot distinguish an accidental BT.601 RGB conversion.
    // Equal-width color bars let us sample the center of an H.264 macroblock.
    fn sdr_color_bars(force_cpu: bool) -> Result<()> {
        let expected = [16u8, 43, 126, 208, 235, 63, 173, 32];
        let width = SDR_BARS.len() * 32;
        let row: Vec<_> = SDR_BARS
            .into_iter()
            .flat_map(|[r, g, b]| [b, g, r, 255].repeat(32))
            .collect();
        let source = Frame {
            width: width as u32,
            height: 128,
            pixels: Pixels::Bgra(row.repeat(128)),
        };
        let mut encoder = Encoder::new(
            c"libopenh264",
            (width as i32, 128),
            30,
            4000,
            ptr::null_mut(),
        )
        .unwrap();
        let (mut decoder, backend) = Decoder::probe(force_cpu, 0)?;
        for i in 0..12 {
            if let Some((bytes, _)) = encoder.encode(&source, i == 0)?
                && let Some((_, _, hw)) = decoder.decode(&bytes)?
            {
                ensure!(hw != force_cpu, "expected the selected decode path");
                let (y, stride) = decoder.luma(width, 128).unwrap();
                let mut actual = [0u8; 8];
                for (i, value) in actual.iter_mut().enumerate() {
                    *value = y[64 * stride + i * 32 + 16];
                }
                eprintln!("SDR H.264 luma {actual:?}, BT.709 reference {expected:?}");
                assert!(actual.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 3));
                return rendered_bars(&decoder, width, 128, backend);
            }
        }
        anyhow::bail!("no color bar decoded")
    }
    #[test]
    fn sdr_desktop_encodes_local_color_bars_with_bt709_luma() -> Result<()> {
        sdr_color_bars(true)
    }
    #[test]
    #[ignore = "requires D3D11 hardware H.264 decode and video processing"]
    fn sdr_desktop_hardware_color_bars_match_local_windows() -> Result<()> {
        sdr_color_bars(false)
    }
    fn round_trip(name: &CStr, force_cpu: bool) -> Result<bool> {
        let dims = (640, 360);
        let Some(mut encoder) = Encoder::new(name, dims, 30, 2000, ptr::null_mut()) else {
            return Ok(false);
        };
        let (mut decoder, _) = Decoder::probe(force_cpu, 0)?;
        let pixels = Frame {
            width: 640,
            height: 360,
            pixels: Pixels::Bgra(vec![105; 640 * 360 * 4]),
        };
        let mut pictures = 0;
        for i in 0..16 {
            if let Some((data, _)) = encoder.encode(&pixels, i == 0)?
                && let Some((w, h, hw)) = decoder.decode(&data)?
            {
                ensure!((w, h) == dims && (!force_cpu || !hw));
                ensure!(decoder.present()?);
                pictures += 1;
            }
        }
        ensure!(pictures >= 3, "Only {pictures} complete H.264 pictures");
        Ok(true)
    }
    #[test]
    fn software_h264_round_trip() -> Result<()> {
        ensure!(round_trip(c"libopenh264", true)?);
        Ok(())
    }
    #[test]
    #[ignore = "probe optional hardware encoders on a GPU-equipped Windows host"]
    fn installed_hardware_h264_round_trips() -> Result<()> {
        let mut count = 0;
        for &candidate in &ENCODERS[..3] {
            let available = round_trip(candidate, false)?;
            eprintln!(
                "{}: {}",
                candidate.to_str()?,
                if available {
                    "encoded and decoded"
                } else {
                    "unavailable"
                }
            );
            count += usize::from(available);
        }
        ensure!(count > 0, "No usable Windows hardware H.264 encoder");
        Ok(())
    }

    #[test]
    #[ignore = "requires a D3D11 adapter with NVENC, QSV or AMF"]
    fn encodes_shared_d3d11_texture_without_readback() -> Result<()> {
        texture_round_trip(false, false)
    }

    #[test]
    #[ignore = "requires hardware H.264 and GPU video processing"]
    fn cpu_encoder_fallback_reads_only_scaled_nv12_and_preserves_colors() -> Result<()> {
        texture_round_trip(true, false)
    }

    #[test]
    #[ignore = "requires hardware H.264 plus the Windows WARP adapter"]
    fn cpu_encoder_keeps_bgra_fallback_on_a_non_video_adapter() -> Result<()> {
        texture_round_trip(true, true)
    }

    fn texture_round_trip(cpu_input: bool, software_surface: bool) -> Result<()> {
        use windows::Win32::{
            Foundation::HMODULE,
            Graphics::{
                Direct3D::*,
                Direct3D11::*,
                Dxgi::{Common::*, *},
            },
        };
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };
        let mut count = 0;
        for i in 0.. {
            let adapter = match unsafe { factory.EnumAdapters1(i) } {
                Ok(a) => a,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            let name = match unsafe { adapter.GetDesc1()? }.VendorId {
                0x10de => c"h264_nvenc",
                0x8086 => c"h264_qsv",
                0x1002 => c"h264_amf",
                _ => continue,
            };
            let mut device = None;
            let source_adapter = if software_surface { None } else { Some(adapter.cast::<IDXGIAdapter>()?) };
            unsafe {
                D3D11CreateDevice(
                    source_adapter.as_ref(),
                    if software_surface { D3D_DRIVER_TYPE_WARP } else { D3D_DRIVER_TYPE_UNKNOWN },
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    None,
                )?
            };
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 1280,
                Height: 720,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
                ..Default::default()
            };
            let row: Vec<_> = SDR_BARS
                .into_iter()
                .flat_map(|[r, g, b]| [b, g, r, 255].repeat(160))
                .collect();
            let bgra = row.repeat(720);
            let initial = D3D11_SUBRESOURCE_DATA {
                pSysMem: bgra.as_ptr().cast(),
                SysMemPitch: 1280 * 4,
                SysMemSlicePitch: 0,
            };
            let mut texture = None;
            unsafe {
                device
                    .unwrap()
                    .CreateTexture2D(&desc, Some(&initial), Some(&mut texture))?
            };
            let texture = texture.unwrap();
            let Some(mut encoder) = Encoder::new(name, (640, 360), 30, 2500,
                if cpu_input { ptr::null_mut() } else { texture.as_raw() })
            else {
                eprintln!("{} cannot import this adapter", name.to_str()?);
                continue;
            };
            let frame = Frame {
                width: 1280,
                height: 720,
                pixels: Pixels::Texture(texture),
            };
            let (mut decoder, _) = Decoder::probe(false, 0)?;
            let mut verified = false;
            for k in 0..12 {
                let began = std::time::Instant::now();
                if let Some((packet, _)) = encoder.encode(&frame, k == 0)?
                    && let Some((w, h, _)) = decoder.decode(&packet)?
                {
                    verify_stage_times(&encoder, began.elapsed(), cpu_input);
                    ensure!((w, h) == (640, 360));
                    rendered_bars(&decoder, w as usize, h as usize, name.to_str()?)?;
                    assert_eq!(encoder.readback_bytes(), if software_surface { 1280 * 720 * 4 }
                        else if cpu_input { 640 * 360 * 3 / 2 } else { 0 },
                        "fallback must scale and convert before reading pixels to the CPU");
                    assert_eq!(encoder.conversion_error().is_some(), software_surface,
                        "unsupported GPU conversion must preserve the compatible CPU path");
                    verified = true;
                    break;
                }
            }
            ensure!(verified, "GPU encoder produced no test picture");
            eprintln!("{} GPU texture round-trip verified", name.to_str()?);
            count += 1;
        }
        ensure!(count > 0, "No native GPU texture encoder found");
        Ok(())
    }
}
