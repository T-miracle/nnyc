use crate::streams::{Capture, Playback, Profile};
use crate::{
    Init,
    audio_device::{Speaker, Worker},
    codecs::{DamagedPicture, Decoder},
    overlay,
};
use anyhow::Result;
use reactor_webrtc as rtc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::{collections::VecDeque, sync::Condvar, thread, time::Instant};

const SEND_QUEUE_LIMIT: usize = 3;


#[derive(Default)]
pub struct Feedback {
    key: AtomicBool,
    bitrate: AtomicU32,
    pub captured: AtomicU32,
    pub submitted: AtomicU32,
    pub encoded: AtomicU32,
    pub allocation: AtomicU32,
}

impl Feedback {
    pub fn apply(&self, capture: &mut Capture) {
        if self.key.swap(false, Ordering::Relaxed) {
            capture.request_keyframe();
        }
        let rate = self.bitrate.swap(0, Ordering::Relaxed);
        if rate > 0 {
            capture.rate_feedback(rate);
        }
    }
}

/// Reserve the external H.264 codec before the peer caches its SDP capabilities.
/// The receiver also reserves it because its decoder is attached as a frame transform.
pub struct ExternalH264 {
    video: rtc::VideoTrack,
    pending: Arc<Mutex<std::collections::VecDeque<rtc::EncodedVideoFrame>>>,
}
impl ExternalH264 {
    pub fn register(factory: &rtc::PeerConnectionFactory, counters: Arc<Feedback>) -> Result<Self> {
        let pending = Arc::new(Mutex::new(std::collections::VecDeque::<
            rtc::EncodedVideoFrame,
        >::with_capacity(3)));
        let mut options = rtc::VideoTrackOptions::default();
        options.encoder = Some(Self::inline_encoder(pending.clone(), counters));
        let rtc::LocalVideoTrack::Raw(video) =
            factory.create_video_track_with_options("deskstream-h264-clock", options)?
        else {
            anyhow::bail!("Native video encoder callback unavailable");
        };
        Ok(Self { video, pending })
    }

    fn inline_encoder(
        slot: Arc<Mutex<std::collections::VecDeque<rtc::EncodedVideoFrame>>>,
        counters: Arc<Feedback>,
    ) -> rtc::TrackVideoEncoder {
        rtc::TrackVideoEncoder::Inline(Box::new(move |request| {
            let mut pending = slot.lock().unwrap();
            // Inline encoders receive refresh requests on the raw-frame callback.
            // Keep sending valid deltas until capture supplies the requested IDR.
            if request.request_key_frame {
                if let Some(idr) = pending.iter().rposition(|frame| frame.is_key_frame) {
                    pending.drain(..idr);
                } else {
                    counters.key.store(true, Ordering::Relaxed);
                }
            }
            let mut frame = pending.pop_front()?;
            counters.encoded.fetch_add(1, Ordering::Relaxed);
            frame.rtp_timestamp = request.rtp_timestamp;
            Some(frame)
        }))
    }
}

/// Pass Annex-B access units straight from the selected Windows encoder to libwebrtc.
/// Keep at most three access units while waiting for the WebRTC encoder callback.
pub struct HostTracks {
    video: Arc<rtc::VideoTrack>,
    audio: Arc<rtc::AudioTrack>,
    pending: Arc<Mutex<VecDeque<rtc::EncodedVideoFrame>>>,
}

pub fn sender(
    pc: &rtc::PeerConnection,
    factory: &rtc::PeerConnectionFactory,
    external: ExternalH264,
    feedback: Arc<Feedback>,
) -> Result<HostTracks> {
    let ExternalH264 { video, pending } = external;
    let tx = pc.add_transceiver(rtc::MediaKind::Video, rtc::TransceiverDirection::SendOnly)?;
    tx.set_track(&video)?;
    tx.set_codec_preferences(&[rtc::VideoCodec::H264])?;
    tx.set_send_bitrate(
        Some(150_000),
        Some(desk_stream_settings::DEFAULT_KBPS as i32 * 1000),
    )?;
    let fb = feedback.clone();
    video.on_encoder_feedback(move |message| match message {
        rtc::EncoderFeedback::KeyFrameRequest => fb.key.store(true, Ordering::Relaxed),
        rtc::EncoderFeedback::RateUpdate { bitrate_bps, .. } => {
            fb.allocation.store(bitrate_bps, Ordering::Relaxed);
            fb.bitrate.store(bitrate_bps, Ordering::Relaxed)
        }
        _ => {}
    })?;
    let mut audio_options = rtc::AudioTrackOptions::default();
    audio_options.source = rtc::AudioTrackSource::LocalPush;
    audio_options.echo_cancellation = Some(false);
    audio_options.noise_suppression = Some(false);
    audio_options.auto_gain_control = Some(false);
    audio_options.high_pass_filter = Some(false);
    let audio = factory.create_audio_track_with_options("desktop-audio", audio_options)?;
    let tx = pc.add_transceiver(rtc::MediaKind::Audio, rtc::TransceiverDirection::SendOnly)?;
    tx.set_track(&audio)?;
    Ok(HostTracks {
        video: Arc::new(video),
        audio: Arc::new(audio),
        pending,
    })
}

impl HostTracks {
    pub fn discard_pending(&self) {
        self.pending.lock().unwrap().clear();
    }

    /// Reuse the negotiated tracks after Windows unlocks, with a fresh encoder and keyframe.
    pub fn capture(
        &self,
        init: &Init,
        profile: Profile,
        feedback: Arc<Feedback>,
        epoch: Option<u64>,
    ) -> Result<Capture> {
        let pending = self.pending.clone();
        let video = self.video.clone();
        self.discard_pending();
        let clock_pixels = Mutex::new(Vec::new());
        let pulse = Arc::new(move |w: u32, h: u32| -> Result<()> {
            let mut pixels = clock_pixels.lock().unwrap();
            pixels.resize(w as usize * h as usize * 4, 0);
            video.push_frame(rtc::VideoFrame::new(&pixels, w, h))?;
            Ok(())
        });
        let nudge = pulse.clone();
        let backlog = pending.clone();
        let can_encode = move || -> Result<bool> {
            let size = {
                let q = backlog.lock().unwrap();
                q.back().filter(|_| q.len() >= SEND_QUEUE_LIMIT).map(|f| (f.width, f.height))
            };
            if let Some((w, h)) = size {
                // WebRTC may drop timing pulses. Give it another opportunity to
                // take the queued access unit without encoding a new reference.
                nudge(w, h)?;
            }
            Ok(size.is_none())
        };
        let submit = move |(data, key): (Vec<u8>, bool), w: u32, h: u32| -> Result<()> {
            feedback.captured.fetch_add(1, Ordering::Relaxed);
            let mut slot = pending.lock().unwrap();
            if key {
                slot.clear();
            }
            slot.push_back(rtc::EncodedVideoFrame {
                data,
                is_key_frame: key,
                width: w,
                height: h,
                rtp_timestamp: 0,
            });
            drop(slot);
            feedback.submitted.fetch_add(1, Ordering::Relaxed);
            pulse(w, h)
        };
        let audio = Worker::capture(
            self.audio.clone(),
            init.test_source,
            init.loopback_device.clone(),
        )?;
        Capture::start(init, profile, epoch, audio, can_encode, submit)
    }
}

struct Ingress {
    queue: VecDeque<(Vec<u8>, bool, bool)>,
    wait_key: bool,
    closed: bool,
    revision: u64,
    require_stamps: bool,
}
impl Ingress {
    // Keep a queued replacement IDR and the deltas that depend on it. A bad
    // picture may finish decoding after the network callback has queued a repair.
    fn damaged(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        if let Some(index) = self.queue.iter().rposition(|frame| frame.1) {
            self.queue.drain(..index);
            self.queue[0].2 = true;
            self.wait_key = false;
        } else {
            self.queue.clear();
            self.wait_key = true;
        }
    }
}
pub struct Output {
    cursor_metadata: Arc<AtomicBool>,
    ingress: Arc<(Mutex<Ingress>, Condvar)>,
    thread: Option<thread::JoinHandle<Result<()>>>,
    speaker: Speaker,
    refresh: Arc<AtomicBool>,
}
impl Drop for Output {
    fn drop(&mut self) {
        let (lock, wake) = &*self.ingress;
        lock.lock().unwrap().closed = true;
        wake.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
impl Output {
    pub fn new(
        playback: &mut Playback,
        init: &Init,
        prepared: Option<(Decoder, &'static str)>,
    ) -> Result<Self> {
        let hwnd = overlay::child(if init.headless { 0 } else { init.hwnd })?;
        let (mut decoder, name) = match prepared {
            Some((mut decoder, name)) if !init.force_software || name == "ffmpeg_h264" => {
                decoder.bind_window(hwnd);
                (decoder, name)
            }
            _ => Decoder::probe(init.force_software, hwnd)?,
        };
        playback.backend.store(
            if name == "d3d11va_h264" { 1 } else { 2 },
            Ordering::Release,
        );
        let state = playback.clone();
        let speaker = Speaker::new(state.clone(), init.headless)?;
        let ingress = Arc::new((
            Mutex::new(Ingress {
                queue: VecDeque::with_capacity(7),
                wait_key: true,
                closed: false,
                revision: 0,
                require_stamps: false,
            }),
            Condvar::new(),
        ));
        let consumer = ingress.clone();
        let refresh = Arc::new(AtomicBool::new(false));
        let need_key = refresh.clone();
        let cursor_metadata = Arc::new(AtomicBool::new(false));
        let negotiated_cursor = cursor_metadata.clone();
        let thread = thread::Builder::new()
            .name("H264 presentation".into())
            .spawn(move || {
                #[cfg(feature = "optical-check")]
                let marker = crate::optical::Marker::configured()?;
                #[cfg(feature = "optical-check")]
                let last = AtomicU32::new(u32::MAX);
                let mut software = name == "ffmpeg_h264";
                let mut shown_cursor = None;
                let mut last_present = None::<Instant>;
                loop {
                    let (lock, wake) = &*consumer;
                    let (mut q, _) = wake
                        .wait_timeout_while(lock.lock().unwrap(), std::time::Duration::from_millis(16), |q| !q.closed && q.queue.is_empty())
                        .unwrap();
                    if q.closed {
                        return Ok(());
                    }
                    let Some((data, key, reset)) = q.queue.pop_front() else {
                        drop(q);
                        decoder.refresh_surface()?;
                        #[cfg(test)]
                        { *state.viewport.lock().unwrap() = decoder.viewport(); }
                        continue;
                    };
                    let revision = q.revision;
                    let require_stamps = q.require_stamps;
                    drop(q);
                    if reset {
                        decoder.flush();
                    }
                    let t = Instant::now();
                    if require_stamps {
                        decoder.require_picture_stamps();
                    }
                    let mut result = decoder.decode(&data);
                    if !software && result.as_ref().is_err_and(|e| !e.is::<DamagedPicture>()) {
                        decoder = Decoder::probe(true, hwnd)?.0;
                        if require_stamps {
                            decoder.require_picture_stamps();
                        }
                        software = true;
                        if key {
                            result = decoder.decode(&data);
                        }
                    }
                    match result {
                        Ok(Some((w, h, hw))) => {
                            if decoder.verified_picture() {
                                state.verified.fetch_add(1, Ordering::Relaxed);
                            }
                            if decoder.decoded_key {
                                let q = lock.lock().unwrap();
                                if revision == q.revision {
                                    need_key.store(false, Ordering::Release);
                                }
                            }
                            state.time.lock().unwrap().add(t.elapsed());
                            state
                                .backend
                                .store(if hw { 1 } else { 2 }, Ordering::Release);
                            state.decoded.fetch_add(1, Ordering::Relaxed);
                            #[cfg(feature = "optical-check")]
                            if let Some(marker) = &marker
                                && let Some((plane, pitch)) = decoder.luma(w as usize, h as usize)
                            {
                                marker.inspect(plane, pitch, w as u32, h as u32, &last);
                            }
                            let epoch = decoder.display_epoch().unwrap_or(0);
                            // Decode queued references in order, but avoid extra GPU presents
                            // while catching up. Always show the first picture of a new display.
                            if epoch == state.display_epoch.load(Ordering::Acquire)
                                && last_present.is_some_and(|t| t.elapsed().as_millis() < 24)
                                && !lock.lock().unwrap().queue.is_empty() {
                                continue;
                            }
                            if decoder.present()? {
                                #[cfg(test)]
                                { *state.viewport.lock().unwrap() = decoder.viewport(); }
                                last_present = Some(Instant::now());
                                state.cadence.lock().unwrap().presented(last_present.unwrap());
                                let mut shape = state.shape.lock().unwrap();
                                *shape = (w, h);
                                state.display_epoch.store(epoch, Ordering::Release);
                                state.rendered.fetch_add(1, Ordering::Release);
                                drop(shape);
                                if negotiated_cursor.load(Ordering::Acquire) {
                                    let shape = decoder.cursor_shape();
                                    if shape != shown_cursor {
                                        crate::emit(serde_json::json!({"type":"presented_cursor","shape":shape}));
                                        shown_cursor = shape;
                                    }
                                }
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            if let Some(damage) = e.downcast_ref::<DamagedPicture>() {
                                state.damaged.fetch_add(1, Ordering::Relaxed);
                                *state.damage_reason.lock().unwrap() = Some(damage.0);
                            }
                            eprintln!("Discarding undecodable prediction chain: {e}");
                            let mut q = lock.lock().unwrap();
                            if revision == q.revision {
                                q.damaged();
                            }
                            need_key.store(true, Ordering::Release);
                        }
                    }
                }
            })?;
        Ok(Self {
            cursor_metadata,
            ingress,
            thread: Some(thread),
            speaker,
            refresh,
        })
    }
    pub fn enable_cursor_metadata(&self, enabled: bool) {
        self.cursor_metadata.store(enabled, Ordering::Release);
    }
    pub fn check(&mut self) -> Result<()> {
        if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
            self.thread
                .take()
                .unwrap()
                .join()
                .map_err(|_| anyhow::anyhow!("Decoder thread panicked"))??;
            anyhow::bail!("Decoder worker stopped")
        }
        Ok(())
    }
    pub fn attach_audio(&self, track: &rtc::AudioTrack) {
        self.speaker.attach(track)
    }
    pub fn video_transform(&self, require_stamps: bool) -> rtc::FrameTransform {
        let ingress = self.ingress.clone();
        ingress.0.lock().unwrap().require_stamps = require_stamps;
        let refresh = self.refresh.clone();
        rtc::FrameTransform::new(move |f| {
            if !f.data.is_empty() && f.data.len() <= 32 * 1024 * 1024 {
                let (lock, wake) = &*ingress;
                let mut q = lock.lock().unwrap();
                if !q.closed {
                    if q.queue.len() >= 7 && !f.is_key_frame {
                        if q.queue.iter().skip(1).any(|frame| frame.1) {
                            q.damaged();
                        } else {
                            refresh.store(true, Ordering::Release);
                            if q.queue.len() >= 12 {
                                q.queue.clear();
                                q.wait_key = true;
                                q.revision = q.revision.wrapping_add(1);
                            }
                        }
                    }
                    if !q.wait_key || f.is_key_frame {
                        let reset = q.wait_key || (f.is_key_frame && q.queue.len() > 1);
                        if reset {
                            q.queue.clear();
                        }
                        q.wait_key = false;
                        q.queue.push_back((f.data.to_vec(), f.is_key_frame, reset));
                        wake.notify_one();
                    } else {
                        refresh.store(true, Ordering::Release);
                    }
                }
            }
            // The external decoder consumes the picture above. Passing it to
            // the factory's no-op decoder also advances WebRTC's receive history.
            // Dropping here never calls FrameDecoded; RTP sequence wrap then
            // clears the assembler and loses references even on a lossless LAN.
            rtc::FrameAction::Forward
        })
    }
    pub fn refresh_requested(&self) -> bool {
        self.refresh.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires Windows D3D11 and audio; hidden synthetic video fixture"]
    fn idle_video_resizes_without_restarting_or_receiving_another_frame() -> Result<()> {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let (created, window) = std::sync::mpsc::channel();
        let (close, shutdown) = std::sync::mpsc::channel::<()>();
        let ui = thread::spawn(move || unsafe {
            let hwnd = CreateWindowExW(0, windows_sys::w!("STATIC"), windows_sys::w!("DeskStream idle resize fixture"),
                WS_POPUP, 0, 0, 800, 450, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null());
            let _ = created.send(hwnd as usize);
            while matches!(shutdown.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)) {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 { DispatchMessageW(&msg); }
                thread::sleep(std::time::Duration::from_millis(2));
            }
            DestroyWindow(hwnd);
        });
        let hwnd = window.recv()?;
        let result = (|| -> Result<()> {
            let mut playback = Playback::default();
            let init = Init { hwnd, muted: true, ..Default::default() };
            let mut output = Output::new(&mut playback, &init, None)?;
            let frame = crate::desktop_capture::Frame { width: 320, height: 180,
                pixels: crate::desktop_capture::Pixels::Bgra(vec![200; 320 * 180 * 4]) };
            let mut encoder = crate::codecs::Encoder::new(c"libopenh264", (320, 180), 30, 1000, std::ptr::null_mut()).unwrap();
            let packet = encoder.encode(&frame, true)?.unwrap();
            output.ingress.0.lock().unwrap().queue.push_back((packet.0, packet.1, false));
            output.ingress.1.notify_one();
            let wait = |size| -> Result<()> {
                let until = Instant::now() + std::time::Duration::from_secs(2);
                while *playback.viewport.lock().unwrap() != size && Instant::now() < until { thread::sleep(std::time::Duration::from_millis(10)); }
                anyhow::ensure!(*playback.viewport.lock().unwrap() == size,
                    "idle video retained the old viewport {:?}, expected {size:?}", *playback.viewport.lock().unwrap());
                Ok(())
            };
            wait((800, 450))?;
            for (w, h) in [(640, 640), (1200, 400), (400, 900), (800, 450)] {
                unsafe { SetWindowPos(hwnd as _, std::ptr::null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE); }
                wait((w as u32, h as u32))?;
            }
            assert_eq!(playback.decoded.load(Ordering::Acquire), 1, "resize must not request another video frame");
            let next_frame = crate::desktop_capture::Frame { width: 320, height: 180,
                pixels: crate::desktop_capture::Pixels::Bgra(vec![90; 320 * 180 * 4]) };
            let next = encoder.encode(&next_frame, false)?.unwrap();
            assert!(!next.1, "resize must preserve delta-frame references");
            output.ingress.0.lock().unwrap().queue.push_back((next.0, false, false));
            output.ingress.1.notify_one();
            let until = Instant::now() + std::time::Duration::from_secs(2);
            while playback.rendered.load(Ordering::Acquire) < 2 && Instant::now() < until { thread::sleep(std::time::Duration::from_millis(10)); }
            assert_eq!(playback.rendered.load(Ordering::Acquire), 2, "next remote picture must replace the repainted picture");
            output.check()?;
            Ok(())
        })();
        let _ = close.send(());
        let _ = ui.join();
        result
    }

    #[test]
    fn damage_keeps_the_latest_queued_key_and_its_dependents() {
        let mut ingress = Ingress {
            queue: [false, true, false, true, false].map(|key| (vec![], key, false)).into(),
            wait_key: false, closed: false, revision: 0, require_stamps: true,
        };
        ingress.damaged();
        assert_eq!((ingress.queue.len(), ingress.wait_key, ingress.revision), (2, false, 1));
        assert_eq!((ingress.queue[0].1, ingress.queue[0].2), (true, true));
        assert!(!ingress.queue[1].1);
        ingress.queue.pop_front();
        ingress.damaged();
        assert!(ingress.queue.is_empty() && ingress.wait_key);
    }
}
