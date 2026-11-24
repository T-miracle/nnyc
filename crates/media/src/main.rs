//! One process owns one authenticated desktop session. Stdio carries signalling and
//! application messages, while all media and application traffic use native WebRTC.
mod audio_device;
mod fragments;
#[cfg(feature = "optical-check")]
mod optical;
mod overlay;
mod stats;
mod streams;

use anyhow::{Context, Result, anyhow, bail, ensure};
use gst::prelude::*;
use gst_webrtc::{
    WebRTCDataChannel, WebRTCDataChannelState, WebRTCPeerConnectionState, WebRTCSDPType,
    WebRTCSessionDescription,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use streams::{Capture, Playback, Profile};

/// ICE credentials come from the authorized signalling service and never appear in stats.
#[derive(Deserialize)]
struct IceServer {
    urls: Vec<String>,
    #[serde(default)]
    username: String,
    #[serde(default)]
    credential: String,
}

/// Initial values are read before construction so media cannot race configuration.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Init {
    profile: Profile,
    hwnd: usize,
    monitor: Option<i32>,
    device: Option<String>,
    /// Optional WASAPI render endpoint ID for isolated system-loopback verification.
    loopback_device: Option<String>,
    ice_servers: Vec<IceServer>,
    relay_only: bool,
    test_source: bool,
    force_software: bool,
    headless: bool,
    muted: bool,
}

/// The receive-only viewer has no outbound RTCP RTT sample. A small ordered DCEP
/// ping measures that peer's round trip on the same selected transport.
#[derive(Default)]
struct Heartbeat {
    serial: u64,
    inflight: Option<(u64, Instant)>,
    rtt_ms: Option<f64>,
}

/// Emit one whole UTF-8 JSON record even when ICE, data, and stats arrive on different threads.
fn emit(message: Value) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

/// Errors from native callbacks must reach the supervising application as structured events.
fn error(message: impl std::fmt::Display) {
    emit(json!({"type":"error","message":message.to_string()}));
}

/// Convert RFC ICE URL spelling and encode TURN credentials as separate URI components.
fn configure_ice(rtc: &gst::Element, init: &Init) -> Result<()> {
    let mut turn = false;
    for server in &init.ice_servers {
        for raw in &server.urls {
            let (scheme, rest) = raw.split_once(':').context("Invalid ICE URL")?;
            ensure!(
                matches!(scheme, "stun" | "turn" | "turns"),
                "Unsupported ICE scheme"
            );
            let mut uri = url::Url::parse(&format!("{scheme}://{}", rest.trim_start_matches('/')))?;
            ensure!(uri.host().is_some(), "ICE URL requires a host");
            if scheme == "stun" {
                rtc.set_property("stun-server", uri.as_str());
            } else {
                if !server.username.is_empty() {
                    // The GStreamer URI parser expects the entire username, including a
                    // TURN REST expiry separator, to be percent escaped.
                    uri.set_username(&server.username)
                        .map_err(|_| anyhow!("Invalid TURN username"))?;
                    uri.set_password(Some(&server.credential))
                        .map_err(|_| anyhow!("Invalid TURN credential"))?;
                }
                ensure!(
                    rtc.emit_by_name::<bool>("add-turn-server", &[&uri.as_str()]),
                    "TURN URL rejected"
                );
                turn = true;
            }
        }
    }
    if init.relay_only {
        ensure!(turn, "A relay-only session requires a TURN server");
        rtc.set_property_from_str("ice-transport-policy", "relay");
    }
    Ok(())
}

/// Attach handlers before the DTLS/SCTP worker can open an incoming or outgoing channel.
fn watch_channel(
    channel: &WebRTCDataChannel,
    slot: &Arc<Mutex<Option<WebRTCDataChannel>>>,
    heartbeat: Arc<Mutex<Heartbeat>>,
) {
    let slot = Arc::downgrade(slot);
    // Incoming channel labels are filled from DCEP OPEN, after prepare-data-channel.
    channel.connect_on_open(move |ch| {
        if ch.label().as_deref() != Some("desktop") {
            ch.close();
            return;
        }
        if let Some(slot) = slot.upgrade() {
            *slot.lock().unwrap() = Some(ch.clone());
            emit(json!({"type":"channel","open":true}));
        }
    });
    channel.connect_on_close(|ch| {
        if ch.label().as_deref() == Some("desktop") {
            emit(json!({"type":"channel","open":false}));
        }
    });
    channel.connect_on_error(|_, e| error(e));
    let fragments = Mutex::new(fragments::Assembly::default());
    channel.connect_on_message_data(move |ch, bytes| {
        if ch.label().as_deref() != Some("desktop") {
            return;
        }
        if let Some(bytes) = bytes {
            match fragments.lock().unwrap().push(bytes.as_ref()) {
                Ok(Some(payload)) => emit(json!({"type":"data","payload":payload})),
                Ok(None) => {}
                Err(e) => error(e),
            }
        }
    });
    channel.connect_on_message_string(move |ch, msg| {
        if ch.label().as_deref() != Some("desktop") {
            return;
        }
        if let Some(msg) = msg.filter(|s| s.len() <= 1_048_576) {
            match serde_json::from_str::<Value>(msg) {
                Ok(wire) => match wire["kind"].as_str() {
                    Some("data") => {
                        if let Some(payload) = wire.get("payload") {
                            emit(json!({"type":"data","payload":payload}));
                        }
                    }
                    Some("ping") => {
                        if let Some(seq) = wire["seq"].as_u64() {
                            let reply = json!({"kind":"pong","seq":seq}).to_string();
                            let _ = ch.send_string_full(Some(&reply));
                        }
                    }
                    Some("pong") => {
                        let mut heartbeat = heartbeat.lock().unwrap();
                        if let Some((seq, sent)) = heartbeat.inflight
                            && wire["seq"].as_u64() == Some(seq)
                        {
                            heartbeat.rtt_ms = Some(sent.elapsed().as_secs_f64() * 1000.);
                            heartbeat.inflight = None;
                        }
                    }
                    _ => error("Unknown desktop channel record"),
                },
                Err(e) => error(e),
            }
        }
    });
}

/// Wait only on the command thread. Waiting from a WebRTC signal callback deadlocks its task.
fn checked(p: &gst::Promise) -> Result<Option<&gst::StructureRef>> {
    ensure!(
        p.wait() == gst::PromiseResult::Replied,
        "WebRTC operation interrupted"
    );
    let reply = p.get_reply();
    if let Some(e) = reply.and_then(|r| r.get::<gst::glib::Error>("error").ok()) {
        return Err(e.into());
    }
    Ok(reply)
}

/// Apply a completed local or remote SDP before relaying it or flushing ICE candidates.
fn set_description(rtc: &gst::Element, action: &str, sdp: &WebRTCSessionDescription) -> Result<()> {
    let promise = gst::Promise::new();
    rtc.emit_by_name::<()>(action, &[sdp, &promise]);
    checked(&promise)?;
    Ok(())
}

/// Create and publish the host offer or viewer answer.
fn describe(rtc: &gst::Element, kind: &str) -> Result<()> {
    let promise = gst::Promise::new();
    rtc.emit_by_name::<()>(
        &format!("create-{kind}"),
        &[&None::<gst::Structure>, &promise],
    );
    let desc = checked(&promise)?
        .context("Empty WebRTC SDP reply")?
        .get::<WebRTCSessionDescription>(kind)?;
    set_description(rtc, "set-local-description", &desc)?;
    emit(json!({"type":"sdp","kind":kind,"sdp":desc.sdp().as_text()?}));
    Ok(())
}

/// A peer's media and DTLS state are destroyed together at process shutdown.
struct Session {
    pipeline: gst::Pipeline,
    rtc: gst::Element,
    channel: Arc<Mutex<Option<WebRTCDataChannel>>>,
    heartbeat: Arc<Mutex<Heartbeat>>,
    offer_needed: Arc<AtomicBool>,
    offered: bool,
    remote_set: bool,
    queued_ice: Vec<(u32, String)>,
    capture: Option<Capture>,
    playback: Playback,
    audio_device: Option<audio_device::AudioDevice>,
    sampler: stats::Sampler,
    relay: bool,
    forced_relay: bool,
    requested_profile: Profile,
}
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}
impl Session {
    /// Construct the graph and hooks before capture or peer negotiation starts.
    fn new(host: bool, init: Init) -> Result<Self> {
        let pipeline = gst::Pipeline::new();
        let rtc = gst::ElementFactory::make("webrtcbin")
            .name("peer")
            .build()?;
        rtc.set_property_from_str("bundle-policy", "max-bundle");
        rtc.set_property("latency", 40u32);
        configure_ice(&rtc, &init)?;
        pipeline.add(&rtc)?;
        let offer_needed = Arc::new(AtomicBool::new(false));
        let need = offer_needed.clone();
        rtc.connect("on-negotiation-needed", false, move |_| {
            need.store(true, Ordering::Release);
            None
        });
        rtc.connect("on-ice-candidate", false, |v| {
            if let (Ok(mline), Ok(c)) = (v[1].get::<u32>(), v[2].get::<String>()) {
                emit(json!({"type":"ice","mline":mline,"candidate":c}));
            }
            None
        });
        let channel = Arc::new(Mutex::new(None));
        let heartbeat = Arc::new(Mutex::new(Heartbeat::default()));
        let slot = channel.clone();
        let clock = heartbeat.clone();
        rtc.connect("prepare-data-channel", false, move |v| {
            if let Ok(ch) = v[1].get::<WebRTCDataChannel>() {
                watch_channel(&ch, &slot, clock.clone());
            }
            None
        });
        rtc.connect_notify(Some("connection-state"), |r, _| {
            let state = format!(
                "{:?}",
                r.property::<WebRTCPeerConnectionState>("connection-state")
            )
            .to_lowercase();
            emit(json!({"type":"state","state":state}));
        });
        let mut playback = Playback::default();
        playback.muted.store(init.muted, Ordering::Relaxed);
        // A fallback relay can be selected before the first stats callback. Begin within
        // its budget whenever TURN is available and promote only on a confirmed direct route.
        let relay_budget = init.relay_only
            || init
                .ice_servers
                .iter()
                .flat_map(|s| s.urls.iter())
                .any(|url| url.starts_with("turn:") || url.starts_with("turns:"));
        let profile = if relay_budget {
            Profile::Low
        } else {
            init.profile
        };
        let capture = if host {
            let monitor = overlay::monitor_handle(init.device.as_deref())?;
            Some(Capture::attach(
                &pipeline,
                &rtc,
                init.test_source,
                init.monitor.unwrap_or(-1),
                monitor,
                profile,
                init.force_software,
            )?)
        } else {
            playback.select_decoder(init.force_software)?;
            let hwnd = overlay::child(if init.headless { 0 } else { init.hwnd })?;
            let view = playback.clone();
            // The RTC owns this closure. A weak reference avoids a pipeline/element cycle.
            let weak = pipeline.downgrade();
            rtc.connect_pad_added(move |_, pad| {
                if pad.direction() != gst::PadDirection::Src {
                    return;
                }
                if let Some(pipeline) = weak.upgrade()
                    && let Err(e) = view.attach(&pipeline, pad, hwnd, init.headless)
                {
                    error(e);
                }
            });
            None
        };
        let session = Self {
            pipeline,
            rtc,
            channel,
            heartbeat,
            offer_needed,
            offered: false,
            remote_set: false,
            queued_ice: Vec::new(),
            capture,
            playback,
            audio_device: match (host, init.test_source, init.headless) {
                (true, false, _) => Some(audio_device::Endpoint::Loopback(init.loopback_device)),
                (false, _, false) => Some(audio_device::Endpoint::Speaker),
                _ => None,
            }
            .map(audio_device::AudioDevice::new),
            sampler: stats::Sampler::default(),
            relay: relay_budget,
            forced_relay: init.relay_only,
            requested_profile: init.profile,
        };
        session.pipeline.set_state(gst::State::Ready)?;
        if host {
            let opts = gst::Structure::builder("options")
                .field("ordered", true)
                .build();
            session
                .rtc
                .emit_by_name::<Option<WebRTCDataChannel>>(
                    "create-data-channel",
                    &[&"desktop", &opts],
                )
                .context("Cannot create desktop data channel")?;
        }
        session.pipeline.set_state(gst::State::Playing)?;
        emit(
            json!({"type":"ready","encoder":session.capture.as_ref().map(|c|c.encoder_name),
                "capture_source":session.capture.as_ref().map(|c|c.source_name),
                "decoder":session.playback.decoder,
                "compatibility":session.capture.as_ref().is_some_and(|c|c.encoder_name=="x264enc") || session.playback.decoder==Some("avdec_h264"),
                "profile":session.capture.as_ref().map_or(profile, |c| c.profile)}),
        );
        Ok(session)
    }

    /// Execute IPC in arrival order and buffer trickle ICE until remote SDP has been applied.
    fn command(&mut self, cmd: Value) -> Result<bool> {
        match cmd["type"].as_str() {
            Some("close") => return Ok(false),
            Some("ice") => {
                let mline = u32::try_from(cmd["mline"].as_u64().context("Invalid ICE mline")?)?;
                let candidate = cmd["candidate"].as_str().context("Missing candidate")?;
                ensure!(candidate.len() < 8192, "ICE candidate too large");
                if self.remote_set {
                    self.rtc
                        .emit_by_name::<()>("add-ice-candidate", &[&mline, &candidate]);
                } else {
                    ensure!(
                        self.queued_ice.len() < 256,
                        "Too many pending ICE candidates"
                    );
                    self.queued_ice.push((mline, candidate.to_owned()));
                }
            }
            Some("sdp") => {
                let kind = match (self.capture.is_some(), cmd["kind"].as_str()) {
                    (true, Some("answer")) => WebRTCSDPType::Answer,
                    (false, Some("offer")) => WebRTCSDPType::Offer,
                    _ => bail!("Unexpected remote SDP type"),
                };
                let text = cmd["sdp"].as_str().context("Missing SDP")?;
                ensure!(text.len() <= 262144, "SDP too large");
                let msg = gst_sdp::SDPMessage::parse_buffer(text.as_bytes())?;
                let desc = WebRTCSessionDescription::new(kind, msg);
                set_description(&self.rtc, "set-remote-description", &desc)?;
                self.remote_set = true;
                for (m, c) in self.queued_ice.drain(..) {
                    self.rtc.emit_by_name::<()>("add-ice-candidate", &[&m, &c]);
                }
                if kind == WebRTCSDPType::Offer {
                    describe(&self.rtc, "answer")?;
                }
            }
            Some("data") => {
                let channel = self
                    .channel
                    .lock()
                    .unwrap()
                    .clone()
                    .context("No desktop channel")?;
                ensure!(
                    channel.ready_state() == WebRTCDataChannelState::Open,
                    "Desktop channel is not open"
                );
                let body = cmd.get("payload").context("Missing data payload")?;
                let payload = json!({"kind":"data","payload":body}).to_string();
                ensure!(payload.len() <= 1_048_576, "Data message exceeds 1 MiB");
                ensure!(
                    channel.buffered_amount() <= 2 * 1024 * 1024,
                    "Desktop channel buffer full"
                );
                if payload.len() <= 48 * 1024 {
                    channel.send_string_full(Some(&payload))?;
                } else {
                    fragments::send(&channel, body)?;
                }
            }
            Some("quality") => {
                let profile = serde_json::from_value(cmd["profile"].clone())?;
                let capture = self
                    .capture
                    .as_mut()
                    .context("Quality changes must reach the host")?;
                self.requested_profile = profile;
                capture.set_profile(if self.relay { Profile::Low } else { profile })?;
                emit(json!({"type":"quality","profile":capture.profile}));
            }
            Some("monitor") => {
                let index = i32::try_from(cmd["index"].as_i64().unwrap_or(-1))?;
                let handle = overlay::monitor_handle(cmd["device"].as_str())?;
                self.capture
                    .as_mut()
                    .context("Monitor changes must reach the host")?
                    .monitor(index, handle, cmd["epoch"].as_u64())?;
            }
            Some("mute") => {
                let muted = cmd["muted"].as_bool().context("Missing muted state")?;
                self.playback.muted.store(muted, Ordering::Relaxed);
                if let Some(volume) = self.pipeline.by_name("volume") {
                    volume.set_property("mute", muted);
                }
                emit(json!({"type":"mute","muted":muted}));
            }
            _ => bail!("Unknown media command"),
        }
        Ok(true)
    }

    /// Sample rendered frames and enforce relay bitrate after ICE actually selects TURN.
    fn stats(&mut self) -> Result<()> {
        let mut stats = self.sampler.read(&self.pipeline, &self.rtc, &self.playback);
        if let Some(ch) = self
            .channel
            .lock()
            .unwrap()
            .clone()
            .filter(|ch| ch.ready_state() == WebRTCDataChannelState::Open)
        {
            let mut clock = self.heartbeat.lock().unwrap();
            if stats["rtt_ms"].is_null() {
                stats["rtt_ms"] = json!(clock.rtt_ms);
            }
            if clock
                .inflight
                .is_none_or(|(_, sent)| sent.elapsed() > Duration::from_secs(5))
            {
                clock.serial = clock.serial.wrapping_add(1);
                let seq = clock.serial;
                let ping = json!({"kind":"ping","seq":seq}).to_string();
                clock.inflight = Some((seq, Instant::now()));
                drop(clock);
                ch.send_string_full(Some(&ping))?;
            }
        }
        if let Some(c) = &mut self.capture {
            match stats["path"].as_str() {
                Some("relay") => self.relay = true,
                Some("direct" | "lan") if !self.forced_relay => self.relay = false,
                _ => {}
            }
            let target = if self.relay {
                Profile::Low
            } else {
                self.requested_profile
            };
            if c.effective_profile(target) != c.profile {
                c.set_profile(target)?;
            }
            if let Some((sw, sh, w, h)) = c.refresh()? {
                emit(
                    json!({"type":"geometry","source_width":sw,"source_height":sh,"width":w,"height":h}),
                );
            }
            if let Some((sw, sh, w, h)) = c.geometry {
                stats["source_width"] = sw.into();
                stats["source_height"] = sh.into();
                stats["width"] = w.into();
                stats["height"] = h.into();
            }
            stats["profile"] = serde_json::to_value(c.profile)?;
            stats["capture_source"] = c.source_name.into();
            stats["encoder"] = c.encoder_name.into();
            stats["compatibility"] = (c.encoder_name == "x264enc").into();
            stats["capture_fps"] = json!(c.capture_fps());
            let (capture_caps, encoder_caps) = c.negotiated_caps();
            stats["capture_caps"] = json!(capture_caps);
            stats["encoder_caps"] = json!(encoder_caps);
        } else {
            stats["decoder"] = json!(self.playback.decoder);
            stats["compatibility"] = (self.playback.decoder == Some("avdec_h264")).into();
            stats["decoder_caps"] = json!(
                self.pipeline
                    .by_name("decoder")
                    .and_then(|d| streams::negotiated_caps(&d, "src"))
            );
        }
        emit(stats);
        Ok(())
    }
}

/// Process bounded stdin records on a reader thread; the session thread owns all mutations.
fn run() -> Result<()> {
    let host = match std::env::args().nth(1).as_deref() {
        Some("host") => true,
        Some("viewer") => false,
        _ => bail!("Usage: desk-media host|viewer"),
    };
    overlay::init_dpi();
    gst::init()?;
    let (tx, rx) = mpsc::sync_channel(64);
    thread::spawn(move || {
        const MAX_LINE: usize = 2 * 1024 * 1024;
        let mut input = io::stdin().lock();
        let mut line = String::new();
        loop {
            line.clear();
            match input
                .by_ref()
                .take(MAX_LINE as u64 + 1)
                .read_line(&mut line)
            {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => {
                    error(e);
                    break;
                }
            }
            if line.len() > MAX_LINE {
                error("IPC record too large");
                break;
            }
            match serde_json::from_str::<Value>(&line) {
                Ok(cmd) => {
                    if tx.send(cmd).is_err() {
                        break;
                    }
                }
                Err(e) => error(e),
            }
        }
    });
    let init = rx.recv().context("Expected init")?;
    ensure!(init["type"] == "init", "First command must be init");
    let mut session = Session::new(host, serde_json::from_value(init)?)?;
    let bus = session.pipeline.bus().context("Pipeline bus")?;
    let mut sample = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(cmd) => match session.command(cmd) {
                Ok(false) => break,
                Ok(true) => {}
                Err(e) => error(e),
            },
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        for msg in bus.iter() {
            match msg.view() {
                gst::MessageView::Error(e) => bail!(
                    "{}: {} ({})",
                    e.src().map(|s| s.name().to_string()).unwrap_or_default(),
                    e.error(),
                    e.debug().unwrap_or_default()
                ),
                gst::MessageView::Latency(_) => {
                    let _ = session.pipeline.recalculate_latency();
                }
                _ => {}
            }
        }
        if (host || session.playback.audio.load(Ordering::Relaxed) > 0)
            && let Some(device) = &mut session.audio_device
        {
            device.poll();
        }
        if host && !session.offered && session.offer_needed.load(Ordering::Acquire) {
            describe(&session.rtc, "offer")?;
            session.offered = true;
        }
        if sample.elapsed() >= Duration::from_secs(1) {
            session.stats()?;
            sample = Instant::now();
        }
    }
    Ok(())
}
fn main() {
    if let Err(e) = run() {
        error(format!("{e:#}"));
        std::process::exit(1);
    }
}
