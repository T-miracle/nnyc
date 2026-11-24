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

/// Caps of the running pad, including memory type, format, dimensions and frame rate.
pub fn negotiated_caps(element: &gst::Element, pad: &str) -> Option<String> {
    Some(element.static_pad(pad)?.current_caps()?.to_string())
}

const ENCODERS: &[(&str, &str)] = &[
    (
        "nvd3d11h264enc",
        "tune=ultra-low-latency preset=p2 rc-mode=cbr bframes=0 zerolatency=true",
    ),
    ("qsvh264enc", "b-frames=0 rate-control=cbr"),
    ("amfh264enc", "usage=ultra-low-latency"),
    ("mfh264enc", "low-latency=true"),
    (
        "x264enc",
        "tune=zerolatency speed-preset=ultrafast bframes=0 key-int-max=30",
    ),
];

/// Open the devices and require output from the chosen branch before starting ICE.
/// GStreamer factories can be installed even when a driver cannot open the codec.
fn probe(branch: &gst::Bin) -> Result<()> {
    let pipeline = gst::Pipeline::new();
    let sink = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .property("num-buffers", 1i32)
        .build()?;
    pipeline.add(branch)?;
    let result = (|| -> Result<()> {
        pipeline.add(&sink)?;
        branch.link(&sink)?;
        pipeline.set_state(gst::State::Playing)?;
        let msg = pipeline
            .bus()
            .context("Probe bus")?
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(3),
                &[gst::MessageType::Error, gst::MessageType::Eos],
            )
            .context("No video buffer within three seconds")?;
        if let gst::MessageView::Error(e) = msg.view() {
            bail!("{}", e.error())
        }
        anyhow::ensure!(
            sink.property::<gst::Structure>("stats")
                .get::<u64>("rendered")?
                > 0,
            "Video probe completed without producing a buffer"
        );
        Ok(())
    })();
    pipeline.set_state(gst::State::Null)?;
    pipeline.remove(branch)?;
    result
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
    pub source_name: &'static str,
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
        force_software: bool,
    ) -> Result<Self> {
        let (capture, video) =
            Self::select_video(test, monitor, handle, profile, force_software, ENCODERS)?;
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

    fn select_video(
        test: bool,
        monitor: i32,
        handle: u64,
        profile: Profile,
        force_software: bool,
        candidates: &[(&'static str, &str)],
    ) -> Result<(Self, gst::Bin)> {
        let mut failures = Vec::new();
        for &(name, properties) in candidates {
            let Some(factory) = gst::ElementFactory::find(name) else {
                continue;
            };
            if name != "x264enc"
                && (force_software || !factory.klass().split('/').any(|label| label == "Hardware"))
            {
                continue;
            }
            match Self::video(test, monitor, handle, profile, name, properties).and_then(
                |candidate| {
                    probe(&candidate.1)?;
                    Ok(candidate)
                },
            ) {
                Ok(candidate) => return Ok(candidate),
                Err(e) => {
                    eprintln!("Capture probe {name} failed: {e:#}");
                    failures.push(format!("{name}: {e:#}"));
                }
            }
        }
        bail!("No usable H.264 capture path. {}", failures.join(", "))
    }

    fn video(
        test: bool,
        monitor: i32,
        handle: u64,
        profile: Profile,
        encoder_name: &'static str,
        properties: &str,
    ) -> Result<(Self, gst::Bin)> {
        let gpu = encoder_name != "x264enc";
        let (source_name, input) = if test && gpu {
            ("d3d11testsrc", "is-live=true pattern=snow".to_owned())
        } else if test {
            ("videotestsrc", "is-live=true pattern=ball".to_owned())
        } else if !gpu {
            let index = crate::overlay::gdi_monitor(monitor, handle)?;
            ("gdiscreencapsrc", format!("cursor=true monitor={index}"))
        } else {
            (
                "d3d11screencapturesrc",
                format!(
                    "capture-api=dxgi show-cursor=true monitor-index={monitor} monitor-handle={handle}"
                ),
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
                "{source_name} name=source {input} ! capsfilter name=capture_rate ! {convert} ! capsfilter name=scale \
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
            source_name,
            test,
            gpu,
            profile,
            geometry: None,
        };
        capture.set_profile(profile)?;
        Ok((capture, video))
    }

    /// Change a source in isolation so switching monitors preserves the negotiated session.
    pub fn monitor(&mut self, index: i32, handle: u64, epoch: Option<u64>) -> Result<()> {
        if self.test {
            bail!("The synthetic source has no physical monitors");
        }
        let gdi_index = if self.gpu {
            None
        } else {
            Some(crate::overlay::gdi_monitor(index, handle)?)
        };
        self.source.set_state(gst::State::Null)?;
        // GstBaseSrc's old streaming task is joined at NULL before publishing this
        // epoch. A queued downstream frame from the previous monitor cannot trigger it.
        let (result, state, _) = self.source.state(gst::ClockTime::from_seconds(5));
        result?;
        anyhow::ensure!(state == gst::State::Null, "Previous monitor did not stop");
        if let Some(index) = gdi_index {
            self.source.set_property("monitor", index);
        } else {
            self.source.set_property("monitor-index", index);
            self.source.set_property("monitor-handle", handle);
        }
        *self.pending_monitor.lock().unwrap() = epoch;
        self.geometry = None;
        self.source.sync_state_with_parent()?;
        Ok(())
    }

    /// Change capture rate, output geometry, and encoder bitrate without changing desktop mode.
    pub fn set_profile(&mut self, profile: Profile) -> Result<()> {
        let profile = self.effective_profile(profile);
        let (_, _, fps, bitrate) = profile.limits();
        self.profile = profile;
        let media = if self.test && self.gpu {
            "video/x-raw(memory:D3D11Memory),width=3840,height=2160"
        } else if self.test {
            "video/x-raw,width=1920,height=1080"
        } else if self.gpu {
            "video/x-raw(memory:D3D11Memory)"
        } else {
            "video/x-raw"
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

    pub fn effective_profile(&self, requested: Profile) -> Profile {
        if self.gpu { requested } else { Profile::Low }
    }

    pub fn capture_fps(&self) -> Option<f64> {
        let caps = self.source.static_pad("src")?.current_caps()?;
        let fps = caps.structure(0)?.get::<gst::Fraction>("framerate").ok()?;
        Some(f64::from(fps.numer()) / f64::from(fps.denom()))
    }

    pub fn negotiated_caps(&self) -> (Option<String>, Option<String>) {
        (
            negotiated_caps(&self.source, "src"),
            negotiated_caps(&self.encoder, "src"),
        )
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
    pub decoder: Option<&'static str>,
    pub video: Arc<AtomicU64>,
    pub audio: Arc<AtomicU64>,
    pub muted: Arc<AtomicBool>,
    /// Counts non-silent post-volume PCM blocks in the headless audio verification path.
    pub non_silent: Arc<AtomicU64>,
}

impl Playback {
    /// A single 64×64 black IDR generated by videotestsrc/x264enc. The SPS/PPS
    /// and IDR are enough to open an actual decoder without starting capture.
    pub fn select_decoder(&mut self, force_software: bool) -> Result<()> {
        const BLACK_FRAME: &str = "AAAAAWdkABSssghNgLUGBgalAAADAAEAAAMAPI8UKkgAAAABaOvMsiwAAAABZYiEBr/+99S3zLLuByK2C6j3opyMge4MGVGifIG9e0bN";
        let mut failures = Vec::new();
        for decoder in ["d3d11h264dec", "avdec_h264"] {
            if (force_software && decoder != "avdec_h264")
                || gst::ElementFactory::find(decoder).is_none()
            {
                continue;
            }
            let desc = format!(
                "dataurisrc uri=\"data:application/octet-stream;base64,{BLACK_FRAME}\" ! h264parse ! {decoder}"
            );
            match gst::parse::bin_from_description(&desc, true)
                .map_err(anyhow::Error::from)
                .and_then(|bin| probe(&bin))
            {
                Ok(()) => {
                    self.decoder = Some(decoder);
                    return Ok(());
                }
                Err(e) => failures.push(format!("{decoder}: {e:#}")),
            }
        }
        bail!("No usable H.264 decoder. {}", failures.join(", "))
    }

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
                let decoder = self
                    .decoder
                    .context("Viewer has no configured H.264 decoder")?;
                let decoder_options = if decoder == "avdec_h264" {
                    "thread-type=slice"
                } else {
                    ""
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
                    ! h264parse ! {decoder} name=decoder {decoder_options} ! {readback} {sink} name=picture sync=false async=false"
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_encoder_failing_during_streaming_falls_back() {
        gst::init().unwrap();
        // Force a bus error on the first encoded buffer. Both candidates use an
        // installed codec, so a registry-only check would accept the broken one.
        let broken = ("x264enc", "tune=zerolatency ! identity error-after=1");
        let candidates = [broken, ("x264enc", "tune=zerolatency key-int-max=30")];
        let select = |choices: &[(&'static str, &str)]| {
            Capture::select_video(true, -1, 0, Profile::High, false, choices)
        };
        assert!(select(&candidates[..1]).is_err());
        let (capture, _) = select(&candidates).unwrap();
        assert_eq!(capture.encoder.property::<u32>("key-int-max"), 30);
        assert_eq!(capture.profile, Profile::Low);
    }
}
