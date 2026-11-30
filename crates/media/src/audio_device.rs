//! Shared-mode WASAPI endpoints. A failed endpoint is reopened on its audio thread
//! while desktop video, Opus timing, and the PeerConnection continue.
use crate::streams::Playback;
use anyhow::Result;
use reactor_webrtc as rtc;
use std::{
    collections::VecDeque,
    ffi::c_void,
    ptr::{self, NonNull},
    sync::{atomic::Ordering, mpsc},
    thread,
    time::{Duration, Instant},
};
unsafe extern "C" {
    fn desk_audio_new(
        capture: i32,
        endpoint: *const u16,
        rate: i32,
        channels: i32,
        error: *mut i32,
    ) -> *mut c_void;
    fn desk_audio_free(e: *mut c_void);
    fn desk_audio_read(e: *mut c_void, pcm: *mut *const i16, count: *mut i32) -> i32;
    fn desk_audio_write(e: *mut c_void, pcm: *const i16, count: i32) -> i32;
}
struct Endpoint(NonNull<c_void>);
impl Drop for Endpoint {
    fn drop(&mut self) {
        unsafe { desk_audio_free(self.0.as_ptr()) }
    }
}
struct Device {
    active: Option<Endpoint>,
    next: Instant,
    failed: bool,
}
impl Device {
    fn new() -> Self {
        Self {
            active: None,
            next: Instant::now(),
            failed: false,
        }
    }
    fn fail(&mut self, err: i32) {
        self.active = None;
        self.next = Instant::now() + Duration::from_secs(2);
        if !self.failed {
            crate::emit(
                serde_json::json!({"type":"audio_state","state":"reconnecting","message":format!("WASAPI {err:#x}")}),
            );
            self.failed = true;
        }
    }
    fn get(
        &mut self,
        input: bool,
        id: Option<&[u16]>,
        rate: i32,
        channels: i32,
    ) -> Option<*mut c_void> {
        if self.active.is_none() && Instant::now() >= self.next {
            let mut err = 0;
            self.active = NonNull::new(unsafe {
                desk_audio_new(
                    input as i32,
                    id.map_or(ptr::null(), |s| s.as_ptr()),
                    rate,
                    channels,
                    &mut err,
                )
            })
            .map(Endpoint);
            if self.active.is_none() {
                self.fail(err)
            } else {
                self.failed = false;
                crate::emit(serde_json::json!({"type":"audio_state","state":"playing"}));
            }
        }
        self.active.as_ref().map(|e| e.0.as_ptr())
    }
}
pub struct Worker {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
impl Worker {
    fn launch(f: impl FnOnce(mpsc::Receiver<()>) + Send + 'static) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("WASAPI endpoint".into())
            .spawn(move || f(rx))?;
        Ok(Self {
            stop: Some(tx),
            thread: Some(thread),
        })
    }
    pub fn capture(track: std::sync::Arc<rtc::AudioTrack>, synthetic: bool, id: Option<String>) -> Result<Self> {
        Self::launch(move |stop| {
            let id = id.map(|s| s.encode_utf16().chain(Some(0)).collect::<Vec<_>>());
            let mut device = Device::new();
            let mut pcm = VecDeque::new();
            let mut phase = 0u32;
            let mut due = Instant::now();
            let mut block = [0i16; 960];
            loop {
                if !matches!(
                    stop.recv_timeout(due.saturating_duration_since(Instant::now())),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    break;
                }
                due = (due + Duration::from_millis(10)).max(Instant::now());
                if synthetic {
                    for pair in block.chunks_exact_mut(2) {
                        phase = (phase + 440) % 48000;
                        pair.fill(if phase < 24000 { 1400 } else { -1400 });
                    }
                } else {
                    if let Some(e) = device.get(true, id.as_deref(), 48000, 2) {
                        for _ in 0..32 {
                            let (mut p, mut n) = (ptr::null(), 0);
                            let rc = unsafe { desk_audio_read(e, &mut p, &mut n) };
                            if rc < 0 {
                                device.fail(rc);
                                break;
                            }
                            if rc == 0 || n == 0 {
                                break;
                            }
                            pcm.extend(unsafe { std::slice::from_raw_parts(p, n as usize) });
                        }
                    }
                    if pcm.len() > 960 * 8 {
                        pcm.drain(..pcm.len() - 960 * 4);
                    }
                    for v in &mut block {
                        *v = pcm.pop_front().unwrap_or(0);
                    }
                }
                if let Err(e) = track.push_frame(rtc::AudioFrame::new(&block, 48000, 2)) {
                    eprintln!("Audio track: {e}");
                    break;
                }
            }
        })
    }
}
type Chunk = (Vec<i16>, i32, i32);
pub struct Speaker {
    tx: mpsc::SyncSender<Chunk>,
    _worker: Worker,
}
impl Speaker {
    pub fn new(playback: Playback, headless: bool) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Chunk>(8);
        let worker = Worker::launch(move |stop| {
            let mut device = Device::new();
            let mut format = (0, 0);
            let mut pending = VecDeque::new();
            loop {
                if !matches!(stop.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                    break;
                }
                if let Ok((samples, rate, channels)) = rx.recv_timeout(Duration::from_millis(4)) {
                    let muted = playback.muted.load(Ordering::Acquire);
                    playback.audio.fetch_add(1, Ordering::Relaxed);
                    if !muted && samples.iter().any(|x| x.unsigned_abs() > 12) {
                        playback.non_silent.fetch_add(1, Ordering::Relaxed);
                    }
                    if headless {
                        continue;
                    }
                    if format != (rate, channels) {
                        device = Device::new();
                        pending.clear();
                        format = (rate, channels);
                    }
                    if muted {
                        pending.clear();
                    } else {
                        pending.extend(samples);
                    }
                }
                if !pending.is_empty() {
                    let (rate, ch) = format;
                    if let Some(e) = device.get(false, None, rate, ch) {
                        let buf = pending.make_contiguous();
                        let rc = unsafe { desk_audio_write(e, buf.as_ptr(), buf.len() as i32) };
                        if rc < 0 {
                            device.fail(rc);
                            pending.clear();
                        } else {
                            pending.drain(..rc as usize);
                        }
                    } else {
                        pending.clear();
                    }
                    let max = (rate * ch / 10) as usize;
                    if pending.len() > max {
                        pending.drain(..pending.len() - max);
                    }
                }
            }
        })?;
        Ok(Self {
            tx,
            _worker: worker,
        })
    }
    pub fn attach(&self, track: &rtc::AudioTrack) {
        let tx = self.tx.clone();
        track.on_frame(move |f| {
            if f.channels > 0 && f.channels <= 8 && f.sample_rate >= 8000 && f.sample_rate <= 192000
            {
                let _ = tx.try_send((f.pcm.to_vec(), f.sample_rate as i32, f.channels as i32));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// An explicit virtual cable keeps the audible output and the user's default endpoints isolated.
    #[test]
    #[ignore = "requires DESK_TEST_LOOPBACK_DEVICE identifying a dedicated render endpoint"]
    fn wasapi_renders_and_captures_a_known_tone() -> Result<()> {
        let id: Vec<u16> = std::env::var("DESK_TEST_LOOPBACK_DEVICE")?
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let (mut input, mut output) = (Device::new(), Device::new());
        let capture = input
            .get(true, Some(&id), 48000, 2)
            .ok_or_else(|| anyhow::anyhow!("Cannot open loopback"))?;
        let speaker = output
            .get(false, Some(&id), 48000, 2)
            .ok_or_else(|| anyhow::anyhow!("Cannot open speaker"))?;
        let mut block = [0i16; 960];
        let mut phase = 0usize;
        let mut sum = 0f64;
        let mut cos = 0f64;
        let mut sin = 0f64;
        let mut samples = 0usize;
        let mut clock = 0usize;
        let deadline = Instant::now() + Duration::from_millis(2200);
        while Instant::now() < deadline {
            for (i, frame) in block.chunks_exact_mut(2).enumerate() {
                frame.fill(
                    ((2. * std::f64::consts::PI * ((phase + i) % 48) as f64 / 48.).sin() * 4000.)
                        as i16,
                );
            }
            let written = unsafe { desk_audio_write(speaker, block.as_ptr(), block.len() as i32) };
            anyhow::ensure!(written >= 0, "WASAPI render failed");
            phase += written as usize / 2;
            loop {
                let (mut p, mut n) = (ptr::null(), 0);
                let rc = unsafe { desk_audio_read(capture, &mut p, &mut n) };
                anyhow::ensure!(rc >= 0, "WASAPI loopback failed");
                if rc == 0 {
                    break;
                }
                for pair in unsafe { std::slice::from_raw_parts(p, n as usize) }.chunks_exact(2) {
                    let x = pair[0] as f64;
                    let angle = 2. * std::f64::consts::PI * (clock % 48) as f64 / 48.;
                    clock += 1;
                    cos += angle.cos() * x;
                    sin += angle.sin() * x;
                    sum += x * x;
                    samples += 1;
                }
            }
            thread::sleep(Duration::from_millis(4));
        }
        let spectral = 2. * (cos * cos + sin * sin) / (samples.max(1) as f64 * sum.max(1.));
        anyhow::ensure!(
            samples > 24000 && spectral > 0.55,
            "Missing 1 kHz tone: {samples} samples, energy fraction {spectral}"
        );
        eprintln!(
            "WASAPI loopback matched 1 kHz across {samples} frames, tone energy {spectral:.3}"
        );
        Ok(())
    }
}
