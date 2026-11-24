//! RTP branches for the captured desktop, WASAPI loopback, and native playback.
use anyhow::{Context, Result, anyhow, bail};
use gst::prelude::*;
use gst_video::prelude::*;
use serde::{Deserialize, Serialize};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

/// Video dimensions and bitrate are independent of the captured Windows display mode.
#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Low,
    #[default]
    Balanced,
    High,
}

impl Profile {
    /// Maximum landscape dimensions, frame rate and encoder kb/s, respectively.
    fn limits(self) -> (i32, i32, i32, u32) {
        match self {
            Self::Low => (1280, 720, 30, 2500),
            Self::Balanced => (1920, 1080, 60, 10000),
            Self::High => (3840, 2160, 60, 38000),
        }
    }
}

/// Retrieve the negotiated raw/video dimensions from an element pad.
pub fn dimensions(element: &gst::Element, pad_name: &str) -> Option<(i32, i32)> {
    let caps = element.static_pad(pad_name)?.current_caps()?;
    let s = caps.structure(0)?;
    Some((s.get("width").ok()?, s.get("height").ok()?))
}

/// Select only installed encoders; the synthetic source may fall back to CPU encoding.
fn encoder(test: bool) -> Result<(&'static str, &'static str)> {
    let options = [
        (
            "nvd3d11h264enc",
            "tune=ultra-low-latency preset=p2 rc-mode=cbr bframes=0 zerolatency=true",
        ),
        ("qsvh264enc", "b-frames=0 rate-control=cbr"),
        ("amfh264enc", "usage=ultra-low-latency"),
        ("mfh264enc", "low-latency=true"),
    ];
    for (name, properties) in options {
        if gst::ElementFactory::find(name).is_some() {
            return Ok((name, properties));
        }
    }
    if test && gst::ElementFactory::find("x264enc").is_some() {
        return Ok(("x264enc", "tune=zerolatency speed-preset=ultrafast"));
    }
    bail!("No Direct3D-compatible H.264 hardware encoder is available")
}

/// Owns the source and output capsfilters while ICE and the RTP transceivers stay alive.
pub struct Capture {
    source: gst::Element,
    /// Consumed by the first source buffer after a requested monitor restart.
    pending_monitor: Arc<Mutex<Option<u64>>>,
    clock_caps: gst::Element,
    scale_caps: gst::Element,
    encoder: gst::Element,
    pub encoder_name: &'static str,
    test: bool,
    gpu: bool,
    pub profile: Profile,
    pub geometry: Option<(i32, i32, i32, i32)>,
}

/// Supply ghost source pads for video and audio to separate webrtcbin RTP tracks.
impl Capture {
    pub fn attach(
        pipeline: &gst::Pipeline,
        rtc: &gst::Element,
        test: bool,
        monitor: i32,
        handle: u64,
        profile: Profile,
    ) -> Result<Self> {
        let (encoder_name, properties) = encoder(test)?;
        let gpu = encoder_name != "x264enc";
        let input = if test && gpu {
            "d3d11testsrc is-live=true pattern=snow name=source".to_owned()
        } else if test {
            "videotestsrc is-live=true pattern=ball name=source".to_owned()
        } else {
            format!(
                "d3d11screencapturesrc capture-api=dxgi show-cursor=true name=source monitor-index={monitor} monitor-handle={handle}"
            )
        };
        let convert = if gpu {
            "d3d11convert add-borders=false"
        } else {
            "videoconvertscale add-borders=false"
        };
        let (_, _, _, bitrate) = profile.limits();
        let video = gst::parse::bin_from_description(
            &format!(
                "{input} ! capsfilter name=capture_rate ! {convert} ! capsfilter name=scale \
            ! {encoder_name} name=encoder bitrate={bitrate} {properties} ! h264parse config-interval=-1 \
            ! rtph264pay pt=96 config-interval=-1 aggregate-mode=zero-latency mtu=1150 \
            ! capsfilter caps=\"application/x-rtp,media=video,encoding-name=H264,clock-rate=90000,payload=96\""
            ),
            true,
        )?;
        let source = video.by_name("source").context("missing video source")?;
        let pending_monitor = Arc::new(Mutex::new(None::<u64>));
        let next_epoch = pending_monitor.clone();
        source
            .static_pad("src")
            .context("capture source pad")?
            .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                if let Some(epoch) = next_epoch.lock().unwrap().take() {
                    crate::emit(serde_json::json!({"type":"monitor_ready","epoch":epoch}));
                }
                gst::PadProbeReturn::Ok
            });
        let clock_caps = video.by_name("capture_rate").unwrap();
        let scale_caps = video.by_name("scale").unwrap();
        let encoder = video.by_name("encoder").unwrap();
        let mut capture = Capture {
            source,
            pending_monitor,
            clock_caps,
            scale_caps,
            encoder,
            encoder_name,
            test,
            gpu,
            profile,
            geometry: None,
        };
        capture.set_profile(profile)?;
        let audio_input = if test {
            "audiotestsrc is-live=true wave=sine volume=0.02"
        } else {
            "interaudiosrc channel=desktop-loopback buffer-time=40000000 latency-time=20000000 period-time=10000000 ! audio/x-raw,format=S16LE,channels=2,rate=48000"
        };
        let audio = gst::parse::bin_from_description(
            &format!(
                "{audio_input} ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2 \
            ! opusenc bitrate=96000 frame-size=10 ! rtpopuspay pt=97 \
            ! capsfilter caps=\"application/x-rtp,media=audio,encoding-name=OPUS,clock-rate=48000,payload=97\""
            ),
            true,
        )?;
        for branch in [&video, &audio] {
            pipeline.add(branch)?;
            let sink = rtc
                .request_pad_simple("sink_%u")
                .context("webrtcbin RTP sink")?;
            sink.property::<gst_webrtc::WebRTCRTPTransceiver>("transceiver")
                .set_direction(gst_webrtc::WebRTCRTPTransceiverDirection::Sendonly);
            branch
                .static_pad("src")
                .context("RTP source")?
                .link(&sink)?;
        }
        Ok(capture)
    }

    /// Change a source in isolation so switching monitors preserves the negotiated session.
    pub fn monitor(&mut self, index: i32, handle: u64, epoch: Option<u64>) -> Result<()> {
        if self.test {
            bail!("The synthetic source has no physical monitors");
        }
        self.source.set_state(gst::State::Null)?;
        // GstBaseSrc's old streaming task is joined at NULL before publishing this
        // epoch. A queued downstream frame from the previous monitor cannot trigger it.
        let (result, state, _) = self.source.state(gst::ClockTime::from_seconds(5));
        result?;
        anyhow::ensure!(state == gst::State::Null, "Previous monitor did not stop");
        self.source.set_property("monitor-index", index);
        self.source.set_property("monitor-handle", handle);
        *self.pending_monitor.lock().unwrap() = epoch;
        self.geometry = None;
        self.source.sync_state_with_parent()?;
        Ok(())
    }

    /// Change capture rate, output geometry, and encoder bitrate without changing desktop mode.
    pub fn set_profile(&mut self, profile: Profile) -> Result<()> {
        let (_, _, fps, bitrate) = profile.limits();
        self.profile = profile;
        let media = if self.test && self.gpu {
            "video/x-raw(memory:D3D11Memory),width=3840,height=2160"
        } else if self.test {
            "video/x-raw,width=1920,height=1080"
        } else {
            "video/x-raw(memory:D3D11Memory)"
        };
        self.clock_caps.set_property(
            "caps",
            format!("{media},framerate={fps}/1").parse::<gst::Caps>()?,
        );
        self.encoder
            .set_property_from_str("bitrate", &bitrate.to_string());
        self.geometry = None;
        let (w, h) = dimensions(&self.source, "src").unwrap_or((1920, 1080));
        self.scale(w, h)?;
        Ok(())
    }

    /// Fit source pixels within the selected profile without padding or upscaling.
    fn scale(&self, w: i32, h: i32) -> Result<()> {
        let (max_w, max_h, _, _) = self.profile.limits();
        let ratio = (f64::from(max_w) / f64::from(w))
            .min(f64::from(max_h) / f64::from(h))
            .min(1.);
        let width = ((w as f64 * ratio) as i32 / 2 * 2).max(2);
        let height = ((h as f64 * ratio) as i32 / 2 * 2).max(2);
        let media = if self.gpu {
            "video/x-raw(memory:D3D11Memory)"
        } else {
            "video/x-raw"
        };
        self.scale_caps.set_property(
            "caps",
            format!("{media},format=NV12,width={width},height={height},pixel-aspect-ratio=1/1")
                .parse::<gst::Caps>()?,
        );
        Ok(())
    }

    /// Recalculate geometry after Windows mode changes. Report actual negotiated dimensions.
    pub fn refresh(&mut self) -> Result<Option<(i32, i32, i32, i32)>> {
        let Some((w, h)) = dimensions(&self.source, "src") else {
            return Ok(None);
        };
        if self.geometry.map(|g| (g.0, g.1)) != Some((w, h)) {
            self.scale(w, h)?;
        }
        let Some((fw, fh)) = dimensions(&self.encoder, "sink") else {
            return Ok(None);
        };
        let geometry = (w, h, fw, fh);
        if self.geometry == Some(geometry) {
            return Ok(None);
        }
        self.geometry = Some(geometry);
        Ok(Some(geometry))
    }
}

/// Decoded buffers observed at the sink, including headless validation sinks.
#[derive(Clone, Default)]
pub struct Playback {
    pub video: Arc<AtomicU64>,
    pub audio: Arc<AtomicU64>,
    pub muted: Arc<AtomicBool>,
    /// Counts non-silent post-volume PCM blocks in the headless audio verification path.
    pub non_silent: Arc<AtomicU64>,
}

impl Playback {
    /// Build fixed codec chains for the agreed H.264/Opus tracks as RTP pads appear.
    pub fn attach(
        &self,
        pipeline: &gst::Pipeline,
        pad: &gst::Pad,
        hwnd: usize,
        headless: bool,
    ) -> Result<()> {
        let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
        let s = caps.structure(0).context("RTP pad has no caps")?;
        let media = s.get::<String>("media")?;
        let encoding = s.get::<String>("encoding-name")?.to_ascii_uppercase();
        #[cfg(feature = "optical-check")]
        let optical = if headless && media == "video" {
            crate::optical::Marker::configured()?
        } else {
            None
        };
        let (desc, count) = match (media.as_str(), encoding.as_str()) {
            ("video", "H264") => {
                let decoder = if gst::ElementFactory::find("d3d11h264dec").is_some() {
                    "d3d11h264dec"
                } else {
                    "avdec_h264"
                };
                let sink = if headless {
                    "fakesink"
                } else {
                    "d3d11videosink enable-navigation-events=false force-aspect-ratio=true"
                };
                #[cfg(feature = "optical-check")]
                let readback = if optical.is_some() && decoder == "d3d11h264dec" {
                    "d3d11download ! videoconvert ! video/x-raw,format=GRAY8 !"
                } else if optical.is_some() {
                    "videoconvert ! video/x-raw,format=GRAY8 !"
                } else {
                    ""
                };
                #[cfg(not(feature = "optical-check"))]
                let readback = "";
                (
                    format!(
                        "queue max-size-time=150000000 max-size-buffers=0 max-size-bytes=0 ! rtph264depay request-keyframe=true wait-for-keyframe=true \
                    ! h264parse ! {decoder} ! {readback} {sink} name=picture sync=false async=false"
                    ),
                    &self.video,
                )
            }
            ("audio", "OPUS") => {
                let sink = if headless {
                    "audio/x-raw,format=S16LE ! fakesink"
                } else {
                    "audio/x-raw,format=S16LE,channels=2,rate=48000 ! interaudiosink channel=desktop-speaker"
                };
                (
                    format!(
                        "queue ! rtpopusdepay ! opusdec ! audioconvert ! audioresample ! volume name=volume ! {sink} name=sound sync=false async=false"
                    ),
                    &self.audio,
                )
            }
            _ => bail!("Unsupported RTP track {media}/{encoding}"),
        };
        let branch = gst::parse::bin_from_description(&desc, true)?;
        if let Some(volume) = branch.by_name("volume") {
            volume.set_property("mute", self.muted.load(Ordering::Relaxed));
        }
        let sink = branch
            .by_name(if media == "video" { "picture" } else { "sound" })
            .unwrap();
        #[cfg(feature = "optical-check")]
        if let Some(marker) = optical {
            marker.attach(&sink.static_pad("sink").unwrap());
        }
        if media == "video" && hwnd != 0 && !headless {
            let overlay = sink
                .clone()
                .dynamic_cast::<gst_video::VideoOverlay>()
                .map_err(|_| anyhow!("Video sink lacks HWND overlay"))?;
            // The HWND belongs to our running message thread for the life of this worker.
            unsafe {
                overlay.set_window_handle(hwnd);
            }
        }
        let count = count.clone();
        let meter = (headless && media == "audio").then(|| self.non_silent.clone());
        sink.static_pad("sink")
            .unwrap()
            .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                count.fetch_add(1, Ordering::Relaxed);
                if let Some(meter) = &meter
                    && let Some(samples) = info.buffer().and_then(|b| b.map_readable().ok())
                    && samples.as_slice().iter().any(|byte| *byte != 0)
                {
                    meter.fetch_add(1, Ordering::Relaxed);
                }
                gst::PadProbeReturn::Ok
            });
        pipeline.add(&branch)?;
        pad.link(&branch.static_pad("sink").context("Playback input")?)?;
        branch.sync_state_with_parent()?;
        Ok(())
    }
}
