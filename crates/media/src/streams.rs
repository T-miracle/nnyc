mod startup;
mod rate;
#[cfg(test)]
mod perf_tests;

use crate::{
    Init,
    codecs::{ENCODERS, Encoder},
    cursor_feedback::{CursorShape, mark_access_unit},
    desktop_capture::{Desktop, Frame, Pixels},
    overlay,
};
use anyhow::{Result, bail};
use desk_stream_settings::VideoLimits;
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::core::Interface;
/// Video dimensions and bitrate are independent of the captured Windows display mode.
#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Low,
    #[default]
    Balanced,
    High,
}

/// Start cautiously until ICE selects a path and WebRTC supplies the bandwidth allocation.
pub(crate) const RELAY_START_KBPS: u32 = 2500;
// The bundled OpenH264 rejects bitrates above its single-layer level limit.
const OPENH264_MAX_KBPS: u32 = 288_000;

impl Profile {
    fn dimensions(self) -> (i32, i32) {
        match self {
            Self::Low => (1280, 720),
            Self::Balanced => (1920, 1080),
            Self::High => (3840, 2160),
        }
    }
}

#[derive(Clone, Copy)]
struct Settings {
    profile: Profile,
    limits: VideoLimits,
    network: Option<u32>,
    display_max_fps: u32,
    relay: bool,
    monitor: u64,
    revision: u64,
    epoch: Option<u64>,
    cursor_feedback: CursorFeedback,
}

#[derive(Clone, Copy, Default)]
struct CursorFeedback {
    negotiated: bool,
    last_point: Option<Instant>,
}
impl CursorFeedback {
    fn active(self, now: Instant) -> bool {
        self.negotiated
            && self.last_point.is_some_and(|last| {
                now.saturating_duration_since(last) < Duration::from_millis(700)
            })
    }
}
impl Settings {
    fn effective_limits(self, software: bool) -> (u32, u32) {
        let mut cap = desk_stream_settings::selected_fps(Some(desk_stream_settings::MAX_FPS), self.display_max_fps);
        if software || self.relay {
            cap = cap.min(30);
        }
        let (fps, kbps) = self.limits.effective(cap);
        (fps, if software { kbps.min(OPENH264_MAX_KBPS) } else { kbps })
    }
}

type Geometry = (i32, i32, i32, i32);
#[derive(Default)]
struct Actual {
    encoder: &'static str,
    source: &'static str,
    gpu: bool,
    encoder_gpu_input: bool,
    // Actual per-input readback payload and NV12 conversion status, not an FPS setting.
    encoder_readback_bytes: u64,
    conversion_error: Option<i32>,
    capture_adapter: Option<(u32, u32)>,
    // Last GPU probe failure for the selected codec; 7 is first encode, 8 no IDR.
    gpu_fallback: Option<(u8, i32)>,
    fps: u32,
    kbps: u32,
    geometry: Option<Geometry>,
    time: Mean,
    // Prepare/readback/submit/receive wall times; readback is a subset of prepare.
    encode_stages: [Mean; 4],
    capture_time: Mean,
    publish_time: Mean,
    backpressure_skips: u64,
    capture_error: Option<i32>,
    first_capture_ms: Option<u64>,
    first_encoded_ms: Option<u64>,
    capture_ticks: u64,
    encoder_restarts: u64,
    last_encoder_error: Option<i32>,
}
#[derive(Default)]
pub struct Mean {
    total: f64,
    count: u32,
}
impl Mean {
    pub fn add(&mut self, t: Duration) {
        self.total += t.as_secs_f64() * 1000.;
        self.count += 1;
    }
    pub fn take(&mut self) -> Option<f64> {
        let v = std::mem::take(self);
        (v.count > 0).then(|| v.total / v.count as f64)
    }
    /// Read an interval mean without consuming the sample used by legacy stats.
    pub fn peek(&self) -> Option<f64> {
        (self.count > 0).then(|| self.total / self.count as f64)
    }
}
pub struct Capture {
    pub profile: Profile,
    settings: Arc<Mutex<Settings>>,
    actual: Arc<Mutex<Actual>>,
    previous: Option<Geometry>,
    key: Arc<AtomicBool>,
    stop: Option<mpsc::Sender<()>>,
    worker: Option<JoinHandle<Result<()>>>,
    startup: Option<startup::StartupVideo>,
    pub(crate) _audio: crate::audio_device::Worker,
}
impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.take();
        self.startup.take();
        if let Some(t) = self.worker.take() {
            let _ = t.join();
        }
    }
}
fn fit(profile: Profile, w: u32, h: u32) -> (i32, i32) {
    let (mw, mh) = profile.dimensions();
    let r = (mw as f64 / w as f64).min(mh as f64 / h as f64).min(1.);
    (
        ((w as f64 * r) as i32 / 2 * 2).max(2),
        ((h as f64 * r) as i32 / 2 * 2).max(2),
    )
}

fn bitrate_needs_update(current: u32, target: u32, ceiling: u32, elapsed: Duration) -> bool {
    // Always honor a new ceiling when bandwidth permits, even a one-Mbps slider change.
    // Debounce intermediate bandwidth estimates to avoid constantly reopening the encoder.
    current > ceiling
        || (target == ceiling && current != target)
        || (elapsed > Duration::from_secs(2) && current.abs_diff(target) > current / 5)
}

#[cfg(test)]
mod bitrate_tests {
    use super::*;

    #[test]
    #[ignore = "measures capture/codec startup on this unlocked Windows computer"]
    fn measure_desktop_startup_boundaries() -> Result<()> {
        crate::overlay::init_dpi();
        let monitor = overlay::selected_monitor(-1, 0)?;
        for round in 0..3 {
            let begin = Instant::now();
            let mut desktop = Desktop::open(monitor, false);
            let opened = begin.elapsed();
            let frame = desktop.frame(false)?;
            let captured = begin.elapsed();
            let settings = Settings { profile: Profile::Balanced, limits: VideoLimits::default(), network: None,
                display_max_fps: 60, relay: false, monitor, revision: 0, epoch: None, cursor_feedback: Default::default() };
            let (encoder, _) = select_encoder(frame, settings, false, None)?;
            eprintln!("round={round} capture_open_ms={} first_capture_ms={} first_encoded_ms={} source={} encoder={}",
                opened.as_millis(), captured.as_millis(), begin.elapsed().as_millis(), desktop.backend, encoder.name);
        }
        Ok(())
    }

    #[test]
    fn apply_adjacent_manual_rates_and_retain_congestion_hysteresis() {
        assert!(bitrate_needs_update(30_000, 31_000, 31_000, Duration::ZERO));
        assert!(bitrate_needs_update(31_000, 30_000, 30_000, Duration::ZERO));
        assert!(!bitrate_needs_update(30_000, 29_000, 31_000, Duration::from_secs(3)));
        assert!(bitrate_needs_update(30_000, 5_000, 31_000, Duration::from_secs(3)));
        assert!(!bitrate_needs_update(31_000, 31_000, 31_000, Duration::ZERO));
    }

    #[test]
    fn real_h264_encoder_accepts_custom_ceiling_and_obeys_link_budget() -> Result<()> {
        let frame = Frame {
            width: 320,
            height: 180,
            pixels: Pixels::Bgra(vec![96; 320 * 180 * 4]),
        };
        let mut settings = Settings {
            profile: Profile::Balanced,
            limits: VideoLimits::default(),
            network: None,
            display_max_fps: 60,
            relay: false,
            monitor: 0,
            revision: 0,
            epoch: None,
            cursor_feedback: CursorFeedback::default(),
        };
        for (requested, network, expected) in [
            (None, None, 30_000),
            (Some(1_000), None, 1_000),
            (Some(500_000), None, OPENH264_MAX_KBPS),
            (Some(500_000), Some(4_000), 4_000),
        ] {
            settings.limits.max_kbps = requested;
            settings.network = network;
            let (encoder, (idr, key)) = select_encoder(&frame, settings, true, None)?;
            assert_eq!(encoder.kbps, expected);
            assert!(key && !idr.is_empty());
        }
        Ok(())
    }

    #[test]
    #[ignore = "hardware throughput measurement; requires Windows H.264 hardware encoding and D3D11VA"]
    fn high_refresh_h264_encode_decode_and_present() -> Result<()> {
        use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
        struct Preview(HWND);
        impl Drop for Preview {
            fn drop(&mut self) { unsafe { DestroyWindow(self.0); } }
        }
        let hwnd = Preview(unsafe { CreateWindowExW(0, windows_sys::w!("STATIC"), windows_sys::w!("DeskStream codec test"),
            WS_POPUP, 0, 0, 1280, 720, ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null()) });
        anyhow::ensure!(!hwnd.0.is_null(), "could not create the D3D11 presentation target");
        for target in [144, 240] {
            let mut frame = Frame { width: 1280, height: 720, pixels: Pixels::Bgra(vec![96; 1280 * 720 * 4]) };
            let cfg = Settings { profile: Profile::Low, limits: VideoLimits { max_fps: Some(target), ..Default::default() },
                network: None, display_max_fps: target, relay: false, monitor: 0, revision: 0, epoch: None, cursor_feedback: Default::default() };
            let (mut encoder, (idr, _)) = select_encoder(&frame, cfg, false, None)?;
            let (mut decoder, decoder_name) = crate::codecs::Decoder::probe(false, hwnd.0 as usize)?;
            anyhow::ensure!(encoder.fps == target && encoder.name != "libopenh264" && decoder_name == "d3d11va_h264", "requires hardware codecs");
            decoder.decode(&idr)?;
            let start = Instant::now();
            let mut presented = 0;
            for i in 0..720 {
                let offset = (i % 720) * 1280 * 4;
                if let Pixels::Bgra(pixels) = &mut frame.pixels { pixels[offset..offset + 1280 * 4].fill(210); }
                if let Some((packet, _)) = encoder.encode(&frame, false, None)?
                    && let Some((_, _, hardware)) = decoder.decode(&packet)? {
                    anyhow::ensure!(hardware, "hardware decoder fell back");
                    if decoder.present()? { presented += 1; }
                }
            }
            anyhow::ensure!(presented >= 700, "too few frames reached the swap chain: {presented}");
            println!("target={target} encoder={} decoder={decoder_name} presented={presented} pipeline_fps={:.1}",
                encoder.name, presented as f64 / start.elapsed().as_secs_f64());
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires a Windows hardware encoder supporting 500 Mbps"]
    fn hardware_encoder_can_open_at_500_mbps() -> Result<()> {
        let frame = Frame {
            width: 1920,
            height: 1080,
            pixels: Pixels::Bgra(vec![96; 1920 * 1080 * 4]),
        };
        let mut available = 0;
        for name in [c"h264_nvenc", c"h264_qsv", c"h264_amf"] {
            if let Some(mut encoder) = Encoder::new(name, (1920, 1080), 60, 500_000, std::ptr::null_mut()) {
                for probe in 0..12 {
                    if let Some((idr, true)) = encoder.encode(&frame, probe == 0)? {
                        assert!(!idr.is_empty());
                        eprintln!("{} accepted 500000 kbps and emitted an IDR", name.to_string_lossy());
                        available += 1;
                        break;
                    }
                }
            }
        }
        anyhow::ensure!(available > 0, "No available hardware encoder emitted a 500 Mbps IDR");
        Ok(())
    }
}
struct ActiveEncoder {
    codec: Encoder,
    name: &'static str,
    profile: Profile,
    fps: u32,
    kbps: u32,
    gpu_input: bool,
    gpu_fallback: Option<(u8, i32)>,
    capture_adapter: Option<(u32, u32)>,
    size: (i32, i32),
    cursors: FrameCursors,
}
type Packet = (Vec<u8>, bool);

#[derive(Default)]
struct FrameCursors {
    next_pts: i64,
    pending: VecDeque<(i64, CursorShape)>,
}
impl FrameCursors {
    fn submitted(&mut self, shape: Option<CursorShape>) {
        if let Some(shape) = shape {
            // Bound even a faulty encoder that stops emitting. Unknown PTS never grants a local cursor.
            if self.pending.len() >= 128 {
                self.pending.pop_front();
            }
            self.pending.push_back((self.next_pts, shape));
        }
        self.next_pts += 1;
    }
    fn take(&mut self, pts: i64) -> Option<CursorShape> {
        // All encoders use max_b_frames=0. Older absent packets are skipped inputs.
        while self
            .pending
            .front()
            .is_some_and(|(submitted, _)| *submitted < pts)
        {
            self.pending.pop_front();
        }
        if self
            .pending
            .front()
            .is_some_and(|(submitted, _)| *submitted == pts)
        {
            self.pending.pop_front().map(|(_, shape)| shape)
        } else {
            None
        }
    }
}
impl ActiveEncoder {
    fn encode(
        &mut self,
        frame: &Frame,
        key: bool,
        shape: Option<CursorShape>,
    ) -> Result<Option<Packet>> {
        let mut packet = self.codec.encode(frame, key)?;
        self.cursors.submitted(shape);
        if let Some((data, _)) = &mut packet
            && let Some(shape) = self.cursors.take(self.codec.packet_pts())
        {
            mark_access_unit(data, shape);
        }
        Ok(packet)
    }
}
fn select_encoder(
    frame: &Frame,
    settings: Settings,
    software: bool,
    cursor: Option<CursorShape>,
) -> Result<(ActiveEncoder, Packet)> {
    let texture = match &frame.pixels {
        Pixels::Texture(t) => t.as_raw(),
        _ => ptr::null_mut(),
    };
    let capture_adapter = if let Pixels::Texture(tex) = &frame.pixels {
        use windows::Win32::Graphics::Dxgi::IDXGIDevice;
        unsafe {
            tex.GetDevice()
                .and_then(|d| d.cast::<IDXGIDevice>())
                .and_then(|d| d.GetAdapter())
                .and_then(|a| a.GetDesc())
                .ok()
        }
        .map(|a| (a.VendorId, a.DeviceId))
    } else {
        None
    };
    let vendor = capture_adapter.map(|a| a.0).or_else(||
        (!software).then(|| crate::desktop_capture::adapter_vendor(settings.monitor)).flatten());
    let first = match vendor {
        Some(0x10de) => Some("h264_nvenc"),
        Some(0x8086) => Some("h264_qsv"),
        Some(0x1002) => Some("h264_amf"),
        _ => None,
    };
    let mut candidates = ENCODERS.to_vec();
    if let Some(first) = first {
        candidates.sort_by_key(|c| c.to_bytes() != first.as_bytes());
    }
    for name in candidates {
        let label = name.to_str()?;
        let soft = label == "libopenh264";
        if software && !soft {
            continue;
        }
        let profile = if soft { Profile::Low } else { settings.profile };
        let (fps, cap) = settings.effective_limits(soft);
        let kbps = settings.network.unwrap_or(cap).min(cap);
        let size = fit(profile, frame.width, frame.height);
        let direct = !texture.is_null() && matches!(label, "h264_nvenc" | "h264_amf" | "h264_qsv");
        let mut gpu_fallback = None;
        for gpu in [true, false] {
            if gpu && !direct {
                continue;
            }
            let Some(codec) = Encoder::new(
                name,
                size,
                fps,
                kbps,
                if gpu { texture } else { ptr::null_mut() },
            ) else {
                if gpu { gpu_fallback = Encoder::last_open_failure(); }
                continue;
            };
            let mut encoder = ActiveEncoder {
                codec,
                name: label,
                profile,
                fps,
                kbps,
                gpu_input: gpu,
                gpu_fallback,
                capture_adapter,
                size,
                cursors: FrameCursors::default(),
            };
            // Probe with real pixels. Some drivers accept open() but fail or buffer on first submit.
            for i in 0..12 {
                match encoder.encode(frame, i == 0, cursor) {
                    Ok(Some(packet)) if packet.1 => {
                        return Ok((encoder, packet));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        if gpu { gpu_fallback = Some((7, e.downcast_ref::<crate::codecs::EncodeFailure>().map_or(-1, |e| e.0))); }
                        eprintln!("{label}: {e}");
                        break;
                    }
                }
            }
            if gpu && gpu_fallback.is_none() { gpu_fallback = Some((8, 0)); }
        }
    }
    bail!("No H.264 encoder produced an IDR on the selected device")
}

impl Capture {
    pub fn start(
        init: &Init,
        profile: Profile,
        epoch: Option<u64>,
        audio: crate::audio_device::Worker,
        can_encode: impl Fn() -> Result<bool> + Send + 'static,
        publish: impl FnMut(Packet, u32, u32) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let test = init.test_source;
        let force = init.force_software;
        let monitor = if test {
            0
        } else {
            overlay::selected_monitor(
                init.monitor.unwrap_or(-1),
                overlay::monitor_handle(init.device.as_deref())?,
            )?
        };
        let relay = init.relay_only || init.ice_servers.iter().flat_map(|s| &s.urls)
            .any(|url| url.starts_with("turn:") || url.starts_with("turns:"));
        let settings = Arc::new(Mutex::new(Settings {
            profile,
            limits: VideoLimits::default(),
            network: relay.then_some(RELAY_START_KBPS),
            display_max_fps: init
                .display_max_fps
                .unwrap_or(if test { 120 } else { 60 })
                .clamp(1, desk_stream_settings::MAX_FPS),
            relay,
            monitor,
            revision: 0,
            epoch,
            cursor_feedback: CursorFeedback::default(),
        }));
        let publisher = Arc::new(Mutex::new(startup::Publisher::new(publish)));
        let startup = if !test && !force {
            startup::StartupVideo::spawn(settings.clone(), publisher.clone()).ok()
        } else { None };
        let actual = Arc::new(Mutex::new(Actual::default()));
        let key = Arc::new(AtomicBool::new(true));
        let (tx, rx) = mpsc::channel();
        let worker = {
            let settings = settings.clone();
            let actual = actual.clone();
            let key = key.clone();
            thread::Builder::new()
                .name("H264 capture".into())
                .spawn(move || {
                    let mut generation = None;
                    let mut capture = None;
                    let mut encoder: Option<ActiveEncoder> = None;
                    let mut shape = None;
                    let mut fixture = test.then(|| Frame {
                        width: 1920,
                        height: 1080,
                        pixels: Pixels::Bgra(vec![92; 1920 * 1080 * 4]),
                    });
                    let mut tick = 0usize;
                    let mut due = Instant::now();
                    let mut rates = rate::Control::new(0);
                    let mut ack = None;
                    let mut started = Instant::now();
                    loop {
                        match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                            Ok(()) => due = Instant::now(),
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                        }
                        let cfg = *settings.lock().unwrap();
                        if generation != Some(cfg.revision) {
                            started = Instant::now();
                            {
                                let mut a = actual.lock().unwrap();
                                a.first_capture_ms = None;
                                a.first_encoded_ms = None;
                            }
                            capture = (!test).then(|| Desktop::open(cfg.monitor, force));
                            generation = Some(cfg.revision);
                            encoder = None;
                            ack = cfg.epoch;
                        }
                        if ack.is_none() && let Some(enc) = &encoder && !can_encode()? {
                            actual.lock().unwrap().backpressure_skips += 1;
                            due = Instant::now() + Duration::from_secs(1) / enc.fps;
                            continue;
                        }
                        let local_cursor = cfg.cursor_feedback.active(Instant::now());
                        let opening_gpu = capture.as_ref().is_some_and(|c| c.opening_gpu());
                        let capture_started = Instant::now();
                        let frame = if let Some(f) = fixture.as_mut() {
                            if let Pixels::Bgra(buf) = &mut f.pixels {
                                let row = tick % f.height as usize;
                                let off = row * f.width as usize * 4;
                                buf[off..off + f.width as usize * 4].fill(
                                    if tick / f.height as usize % 2 == 0 {
                                        215
                                    } else {
                                        52
                                    },
                                );
                            }
                            tick = tick.wrapping_add(1);
                            &*f
                        } else {
                            capture.as_mut().unwrap().frame(local_cursor)?
                        };
                        let cursor = match &frame.pixels {
                            Pixels::Dib(bitmap) => bitmap.separate_cursor,
                            // The lab scanline fixture has no baked pointer; expose a standard shape only during input.
                            Pixels::Bgra(_) if test && local_cursor => Some(CursorShape::Arrow),
                            _ => None,
                        };
                        let raw = (
                            frame.width,
                            frame.height,
                            matches!(frame.pixels, Pixels::Texture(_)),
                            match &frame.pixels { Pixels::Texture(t) => t.as_raw() as usize, _ => 0 },
                        );
                        // Avoid opening QSV on a temporary GDI frame only to reopen
                        // it on the GPU a moment later. StartupVideo already paints
                        // the selected desktop; this wait is bounded to 250 ms.
                        if encoder.is_none() && !raw.2
                            && started.elapsed() < Duration::from_millis(250)
                            && opening_gpu
                        {
                            due = Instant::now() + Duration::from_millis(8);
                            continue;
                        }
                        {
                            let mut a = actual.lock().unwrap();
                            a.first_capture_ms.get_or_insert(started.elapsed().as_millis() as u64);
                            a.capture_ticks += 1;
                            a.capture_time.add(capture_started.elapsed());
                        }
                        if shape != Some(raw) {
                            // Input-device changes need a new frame pool. CPU and GPU
                            // encoders must never share each other's surface contract.
                            encoder = None;
                            shape = Some(raw)
                        }
                        let mut replacement_packet = None;
                        if let Some(enc) = &mut encoder {
                            let soft = enc.name == "libopenh264";
                            let target_profile = if soft { Profile::Low } else { cfg.profile };
                            let (fps, cap) = cfg.effective_limits(soft);
                            if enc.profile != target_profile || enc.fps != fps {
                                encoder = None;
                            } else {
                                let target = cfg.network.unwrap_or(cap).min(cap);
                                match rates.update(enc, frame, cursor, target, cap) {
                                    Ok(packet) => replacement_packet = packet,
                                    Err(error) => {
                                        eprintln!("Could not change {} bitrate: {error}", enc.name);
                                        if enc.kbps > cap { encoder = None; }
                                    }
                                }
                            }
                        }
                        let begin = Instant::now();
                        let needs_key = key.swap(false, Ordering::AcqRel);
                        let packet = if replacement_packet.is_some() {
                            replacement_packet
                        } else if let Some(enc) = encoder.as_mut() {
                            match enc.encode(frame, needs_key, cursor) {
                                Ok(p) => p,
                                Err(e) => {
                                    eprintln!("Reprobing encoder: {e}");
                                    {
                                        let mut a = actual.lock().unwrap();
                                        a.encoder_restarts += 1;
                                        a.last_encoder_error = e.downcast_ref::<crate::codecs::EncodeFailure>().map(|e| e.0);
                                    }
                                    encoder = None;
                                    None
                                }
                            }
                        } else {
                            None
                        };
                        let packet = if encoder.is_none() {
                            rates.cancel();
                            let (enc, p) = select_encoder(frame, cfg, force, cursor)?;
                            rates = rate::Control::new(cfg.effective_limits(enc.name == "libopenh264").1);
                            encoder = Some(enc);
                            Some(p)
                        } else {
                            packet
                        };
                        let enc = encoder.as_ref().unwrap();
                        let elapsed = begin.elapsed();
                        if let Some(mut p) = packet {
                            let publish_started = Instant::now();
                            if let Some(epoch) = cfg.epoch { crate::cursor_feedback::mark_display(&mut p.0, epoch); }
                            {
                                let current = settings.lock().unwrap();
                                if current.revision != cfg.revision { continue; }
                                publisher.lock().unwrap().primary(cfg.revision, p, enc.size)?;
                            }
                            if let Some(epoch) = ack.take() {
                                crate::emit(
                                    serde_json::json!({"type":"monitor_ready","epoch":epoch}),
                                );
                            }
                            let mut a = actual.lock().unwrap();
                            a.encoder = enc.name;
                            a.fps = enc.fps;
                            a.kbps = enc.kbps;
                            a.gpu = raw.2;
                            a.encoder_gpu_input = enc.gpu_input;
                            a.gpu_fallback = enc.gpu_fallback;
                            a.encoder_readback_bytes = enc.codec.readback_bytes();
                            a.conversion_error = enc.codec.conversion_error();
                            a.capture_adapter = enc.capture_adapter;
                            a.source = capture.as_ref().map_or("test_pattern", |c| c.backend);
                            a.geometry = Some((raw.0 as i32, raw.1 as i32, enc.size.0, enc.size.1));
                            a.time.add(elapsed);
                            let stages = enc.codec.stages();
                            for (mean, ms) in a.encode_stages.iter_mut().zip([
                                stages.prepare_ms, stages.readback_ms, stages.submit_ms, stages.receive_ms,
                            ]) {
                                mean.add(Duration::from_secs_f64(ms / 1000.));
                            }
                            a.publish_time.add(publish_started.elapsed());
                            a.capture_error = capture.as_ref().and_then(|c| c.last_error);
                            a.first_encoded_ms.get_or_insert(started.elapsed().as_millis() as u64);
                        }
                        due = (due + Duration::from_secs(1) / enc.fps).max(Instant::now());
                    }
                })?
        };
        Ok(Self {
            profile,
            settings,
            actual,
            previous: None,
            key,
            stop: Some(tx),
            worker: Some(worker),
            startup,
            _audio: audio,
        })
    }
    pub fn check(&mut self) -> Result<()> {
        if self.worker.as_ref().is_some_and(|t| t.is_finished()) {
            self.worker
                .take()
                .unwrap()
                .join()
                .map_err(|_| anyhow::anyhow!("Capture thread panicked"))??;
            bail!("Capture worker stopped")
        }
        Ok(())
    }
    pub fn encoder_name(&self) -> &'static str {
        self.actual.lock().unwrap().encoder
    }
    pub fn source_name(&self) -> &'static str {
        self.actual.lock().unwrap().source
    }
    pub fn request_keyframe(&self) {
        self.key.store(true, Ordering::Release)
    }
    /// The viewer understands per-picture cursor feedback on this negotiated connection.
    pub fn enable_cursor_feedback(&self) {
        self.settings.lock().unwrap().cursor_feedback.negotiated = true;
    }
    /// Use local feedback while the viewer actively controls the cursor; inactivity restores the host pointer.
    pub fn note_remote_pointer(&self) {
        let mut settings = self.settings.lock().unwrap();
        if settings.cursor_feedback.negotiated {
            settings.cursor_feedback.last_point = Some(Instant::now());
        }
    }
    pub fn set_relay(&self, relay: bool) {
        self.settings.lock().unwrap().relay = relay;
    }
    pub fn set_display_max_fps(&self, maximum: u32) {
        self.settings.lock().unwrap().display_max_fps = maximum.clamp(1, desk_stream_settings::MAX_FPS);
    }
    pub fn rate_feedback(&mut self, bps: u32) {
        self.settings.lock().unwrap().network = Some((bps / 1000).max(100))
    }
    pub fn effective_profile(&self, p: Profile) -> Profile {
        if self.encoder_name() == "libopenh264" {
            Profile::Low
        } else {
            p
        }
    }
    pub fn set_profile(&mut self, p: Profile) -> Result<()> {
        self.profile = self.effective_profile(p);
        self.settings.lock().unwrap().profile = self.profile;
        Ok(())
    }
    pub fn set_limits(&self, limits: VideoLimits) {
        self.settings.lock().unwrap().limits = limits;
    }
    pub fn monitor(&mut self, index: i32, handle: u64, epoch: Option<u64>) -> Result<()> {
        let synthetic = self.settings.lock().unwrap().monitor == 0;
        let selected = if synthetic { 0 } else { overlay::selected_monitor(index, handle)? };
        let mut s = self.settings.lock().unwrap();
        s.monitor = selected;
        s.cursor_feedback.last_point = None;
        s.revision += 1;
        s.epoch = epoch;
        drop(s);
        if let Some(wake) = &self.stop { let _ = wake.send(()); }
        if let Some(startup) = &self.startup { startup.display_changed(); }
        self.previous = None;
        Ok(())
    }
    pub fn geometry(&self) -> Option<Geometry> {
        self.actual.lock().unwrap().geometry
    }
    pub fn refresh(&mut self) -> Result<Option<Geometry>> {
        let g = self.geometry();
        if self.previous == g {
            return Ok(None);
        }
        self.previous = g;
        Ok(g)
    }
    pub fn take_encode_ms(&self) -> Option<f64> {
        self.actual.lock().unwrap().time.take()
    }
    pub fn startup_times(&self) -> serde_json::Value {
        let a = self.actual.lock().unwrap();
        serde_json::json!({"first_capture_ms":a.first_capture_ms,"first_encoded_ms":a.first_encoded_ms})
    }
    /// Locate a stalled producer without recording pixels, input or driver messages.
    pub fn progress(&self) -> serde_json::Value {
        let mut a = self.actual.lock().unwrap();
        let capture_ms = a.capture_time.take();
        let publish_ms = a.publish_time.take();
        let [prepare_ms, readback_ms, submit_ms, receive_ms] =
            std::array::from_fn(|i| a.encode_stages[i].take());
        serde_json::json!({"capture_ticks":a.capture_ticks,
            "encoder_restarts":a.encoder_restarts,"last_encoder_error":a.last_encoder_error,
            "capture_ms":capture_ms,"encode_ms":a.time.peek(),"publish_ms":publish_ms,
            "backpressure_skips":a.backpressure_skips,"capture_error":a.capture_error,
            "encoder_gpu_input":a.encoder_gpu_input,"gpu_fallback":a.gpu_fallback,
            "encoder_readback_bytes":a.encoder_readback_bytes,"conversion_error":a.conversion_error,
            "capture_adapter":a.capture_adapter,
            "encode_stages":{"prepare_ms":prepare_ms,"readback_ms":readback_ms,
                "submit_ms":submit_ms,"receive_ms":receive_ms}})
    }
    pub fn capture_fps(&self) -> u32 {
        self.actual.lock().unwrap().fps
    }
    pub fn qsv_low_latency(&self) -> Option<bool> {
        (self.encoder_name() == "h264_qsv").then_some(true)
    }
    pub fn limit_stats(&self) -> serde_json::Value {
        let s = *self.settings.lock().unwrap();
        let (fps, kbps) = s.effective_limits(self.encoder_name() == "libopenh264");
        serde_json::json!({"requested":s.limits,"fps":fps,"kbps":kbps,"encoder_kbps":self.actual.lock().unwrap().kbps})
    }
    pub fn negotiated_caps(&self) -> (String, String) {
        let a = self.actual.lock().unwrap();
        (
            format!(
                "video/x-raw{},format=BGRA",
                if a.gpu { "(memory:D3D11Memory)" } else { "" }
            ),
            "video/x-h264,stream-format=byte-stream,alignment=au".into(),
        )
    }
}

#[derive(Clone, Default)]
pub struct Playback {
    #[cfg(test)]
    pub viewport: Arc<Mutex<(u32, u32)>>,
    pub decoded: Arc<AtomicU64>,
    pub verified: Arc<AtomicU64>,
    pub damaged: Arc<AtomicU64>,
    /// Fixed diagnostic category for the last rejected picture; no encoded bytes retained.
    pub damage_reason: Arc<Mutex<Option<&'static str>>>,
    pub rendered: Arc<AtomicU64>,
    pub display_epoch: Arc<AtomicU64>,
    pub audio: Arc<AtomicU64>,
    pub non_silent: Arc<AtomicU64>,
    pub muted: Arc<AtomicBool>,
    pub shape: Arc<Mutex<(i32, i32)>>,
    pub time: Arc<Mutex<Mean>>,
    pub backend: Arc<AtomicU8>,
    pub cadence: Arc<Mutex<PresentCadence>>,
}

/// Actual presentation gaps, independent of decoded-frame and capture counters.
#[derive(Default)]
pub struct PresentCadence {
    last: Option<Instant>,
    gaps_ms: Vec<f64>,
}
impl PresentCadence {
    pub fn presented(&mut self, now: Instant) {
        if let Some(last) = self.last.replace(now) {
            // Stats normally drains once a second; cap storage if that consumer stops.
            if self.gaps_ms.len() < 1024 { self.gaps_ms.push(now.duration_since(last).as_secs_f64() * 1000.0); }
        }
    }
    pub fn take(&mut self) -> (Option<f64>, Option<f64>) {
        self.gaps_ms.sort_unstable_by(f64::total_cmp);
        let p95 = (!self.gaps_ms.is_empty()).then(|| self.gaps_ms[(self.gaps_ms.len() * 95 / 100).min(self.gaps_ms.len()-1)]);
        let maximum = self.last.map(|last| (last.elapsed().as_secs_f64()*1000.0).max(self.gaps_ms.last().copied().unwrap_or(0.0)));
        self.gaps_ms.clear();
        (p95, maximum)
    }
}
impl Playback {
    pub fn name(&self) -> Option<&'static str> {
        match self.backend.load(Ordering::Acquire) {
            1 => Some("d3d11va_h264"),
            2 => Some("ffmpeg_h264"),
            _ => None,
        }
    }
    pub fn take_decode_ms(&self) -> Option<f64> {
        self.time.lock().unwrap().take()
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::*;

    #[test]
    fn only_recent_negotiated_motion_uses_local_feedback() {
        let now = Instant::now();
        let mut feedback = CursorFeedback::default();
        assert!(!feedback.active(now));
        feedback.last_point = Some(now);
        assert!(!feedback.active(now));
        feedback.negotiated = true;
        assert!(feedback.active(now + Duration::from_millis(699)));
        assert!(!feedback.active(now + Duration::from_millis(700)));
    }

    #[test]
    fn delayed_or_skipped_packets_keep_their_own_cursor() {
        let mut cursors = FrameCursors::default();
        cursors.submitted(Some(CursorShape::Arrow));
        cursors.submitted(None);
        cursors.submitted(Some(CursorShape::IBeam));
        assert_eq!(cursors.take(0), Some(CursorShape::Arrow));
        assert_eq!(cursors.take(1), None);
        cursors.submitted(Some(CursorShape::Hand));
        assert_eq!(cursors.take(3), Some(CursorShape::Hand));
        assert_eq!(cursors.take(2), None);
        assert!(cursors.pending.is_empty());
    }

    #[test]
    fn real_encoder_keeps_cursor_metadata_with_corresponding_pixels() -> Result<()> {
        let settings = Settings {
            profile: Profile::Low,
            limits: VideoLimits::default(),
            network: None,
            display_max_fps: 30,
            relay: false,
            monitor: 0,
            revision: 0,
            epoch: None,
            cursor_feedback: CursorFeedback::default(),
        };
        let pattern = |level| Frame {
            width: 96,
            height: 64,
            pixels: Pixels::Bgra(vec![level; 96 * 64 * 4]),
        };
        let first = Some(CursorShape::Arrow);
        let (mut encoder, (idr, _)) = select_encoder(&pattern(64), settings, true, first)?;
        let (mut decoder, _) = crate::codecs::Decoder::probe(true, 0)?;
        assert!(decoder.decode(&idr)?.is_some());
        assert_eq!(decoder.cursor_shape(), first);
        let mut seen = [false; 4];
        seen[3] = true;
        for seq in 0..12 {
            let (level, cursor) = [
                (255, None),
                (0, Some(CursorShape::Hand)),
                (128, Some(CursorShape::IBeam)),
            ][seq % 3];
            if let Some((unit, _)) = encoder.encode(&pattern(level), false, cursor)?
                && let Some((w, h, _)) = decoder.decode(&unit)?
            {
                let (luma, _) = decoder.luma(w as usize, h as usize).expect("fixture luma");
                let (at, expected) = match luma[0] {
                    0..=40 => (1, Some(CursorShape::Hand)),
                    41..=95 => (3, first),
                    200..=255 => (0, None),
                    _ => (2, Some(CursorShape::IBeam)),
                };
                assert_eq!(decoder.cursor_shape(), expected);
                seen[at] = true;
            }
        }
        assert!(seen.iter().all(|&present| present));
        Ok(())
    }
}
