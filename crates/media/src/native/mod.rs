//! Native libwebrtc owns SDP, ICE, DTLS, RTP/RTCP, Opus and SCTP.
//! Capture and presentation reuse the desktop client's probed Windows device paths.
mod channel;
mod connection_stats;
mod datagram;
mod media;

use crate::{
    Init, emit, error, overlay,
    streams::{Playback, Profile},
};
use anyhow::{Context, Result, bail, ensure};
use reactor_webrtc as rtc;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

pub(super) fn factory() -> Result<rtc::PeerConnectionFactory> {
    // FFmpeg owns decoding and presentation. The registered external H.264 slot
    // supplies SDP capabilities and WebRTC's no-op decoder acknowledges consumed
    // pictures, so its RTP packet history can retire. Do not install a second
    // software decoder here: the transform queues each access unit for FFmpeg.
    Ok(rtc::PeerConnectionFactory::builder()
        .with_synthetic_adm()
        .with_metadata(false)
        .build()?)
}

/// A standby worker owns only local codec resources. Peer creation, ICE, audio and
/// capture still begin after the authorized session init and network-policy check.
pub(super) struct Prepared {
    external: media::ExternalH264,
    feedback: Arc<media::Feedback>,
    factory: rtc::PeerConnectionFactory,
    decoder: Option<(crate::codecs::Decoder, &'static str)>,
    #[cfg(windows)]
    _network: Winsock,
}
impl Prepared {
    pub fn new(viewer: bool, software: bool) -> Result<Self> {
        #[cfg(windows)]
        let _network = Winsock::start()?;
        let factory = factory()?;
        let feedback = Arc::new(media::Feedback::default());
        let external = media::ExternalH264::register(&factory, feedback.clone())?;
        let decoder = if viewer { Some(crate::codecs::Decoder::probe(software, 0)?) } else { None };
        Ok(Self { external, feedback, factory, decoder, #[cfg(windows)] _network })
    }
}

pub fn run(host: bool, mut init: Init, commands: mpsc::Receiver<Value>, prepared: Prepared) -> Result<()> {
    ensure!(
        !init.relay_only
            || init
                .ice_servers
                .iter()
                .flat_map(|s| &s.urls)
                .any(|url| url.starts_with("turn:") || url.starts_with("turns:")),
        "Relay-only mode requires a TURN server"
    );
    let mut config = rtc::RtcConfiguration::default();
    config.bundle_policy = rtc::BundlePolicy::MaxBundle;
    config.ice_transport_type = if init.relay_only {
        rtc::IceTransportsType::Relay
    } else {
        rtc::IceTransportsType::All
    };
    config.ice_servers = init
        .ice_servers
        .iter()
        .map(|s| rtc::IceServer {
            urls: s.urls.clone(),
            username: s.username.clone(),
            password: s.credential.clone(),
        })
        .collect();
    let Prepared { external, feedback, factory, decoder, #[cfg(windows)] _network } = prepared;
    let (incoming, channels) = mpsc::sync_channel(2);
    let use_datagrams = Arc::new(AtomicBool::new(false));
    let incoming_mode = use_datagrams.clone();
    let (received, tracks) = mpsc::sync_channel(4);
    let local_candidates = Arc::new(std::sync::Mutex::new(connection_stats::Candidates::default()));
    let gathered = local_candidates.clone();
    let mut remote_candidates = connection_stats::Candidates::default();
    let observer = rtc::PeerConnectionObserver::new()
        .on_ice_candidate(move |c| {
            if !c.candidate.is_empty() {
                gathered.lock().unwrap().observe(&c.candidate);
                emit(json!({"type":"ice", "candidate":c.candidate, "mline":c.sdp_mline_index.unwrap_or(0)}));
            }
        })
        .on_connection_state_change(|state| {
            emit(json!({"type":"state", "state":format!("{state:?}").to_lowercase()}));
        })
        .on_data_channel(move |c| {
            // Register the receive callback before libwebrtc delivers the first
            // control records, including the frame-acknowledgement challenge.
            let label = if incoming_mode.load(Ordering::Acquire) { datagram::LABEL } else { "desktop" };
            if c.label() == label {
                let _ = incoming.try_send(channel::DesktopChannel::new(c));
            }
        })
        .on_track(move |t| {
            let _ = received.try_send(t);
        });
    let pc = factory.create_peer_connection(&config, observer)?;
    let mut requested = init.profile;
    let mut relay = init.relay_only
        || config
            .ice_servers
            .iter()
            .flat_map(|s| &s.urls)
            .any(|s| s.starts_with("turn:") || s.starts_with("turns:"));
    let initial = if relay { Profile::Low } else { requested };
    if host {
        let start_kbps = if relay { crate::streams::RELAY_START_KBPS } else { desk_stream_settings::DEFAULT_KBPS };
        pc.set_bitrate(
            Some(100_000),
            Some(start_kbps as i32 * 1000),
            Some(desk_stream_settings::MAX_KBPS as i32 * 1000),
        )?;
    }
    let mut playback = Playback::default();
    playback.muted.store(init.muted, Ordering::Relaxed);
    let host_tracks = if host {
        Some(media::sender(&pc, &factory, external, feedback.clone())?)
    } else { None };
    let mut capture = host_tracks.as_ref().filter(|_| !init.desktop_paused)
        .map(|tracks| tracks.capture(&init, initial, feedback.clone(), None)).transpose()?;
    let mut output = if !host {
        Some(media::Output::new(&mut playback, &init, decoder)?)
    } else {
        None
    };
    // Reserve the application m-line before we know which control protocol the
    // viewer supports. This local negotiated channel never sends a DCEP OPEN.
    let _reservation = if host {
        Some(pc.create_data_channel("deskstream-sdp-reservation")?)
    } else {
        None
    };
    let mut channel: Option<channel::DesktopChannel> = None;
    let mut remote_tracks = Vec::new();
    let mut transform = None;
    // Set by the receive transform only while it is missing a decodable reference.
    let mut remote_set = false;
    let mut queued = Vec::new();
    let mut last = (Instant::now(), 0_u64, 0_u64);
    let mut previous_video = None;
    let mut presentation = crate::presentation::Presentation::default();
    let mut ready_reported = false;
    let mut peer_cursor_feedback = false;
    let capture_deadline = Instant::now() + Duration::from_secs(18);
    let publish = |desc: rtc::SessionDescription, kind: &str, cursor_feedback: bool| -> Result<()> {
        if kind == "answer" {
            check_video_answer(&desc.sdp)?;
        }
        pc.set_local_description(&desc)?;
        let wire = advertise_capabilities(&desc.sdp, kind == "offer" || use_datagrams.load(Ordering::Acquire), cursor_feedback, host)?;
        emit(json!({"type":"sdp","kind":kind,"sdp":wire}));
        Ok(())
    };
    if host {
        publish(pc.create_offer()?, "offer", true)?;
    }
    loop {
        for c in channels.try_iter() {
            if !host && channel.is_none() {
                channel = Some(c?);
            }
        }
        for track in tracks.try_iter() {
            if let Some(out) = &output
                && let Some(audio_track) = track.as_audio()
            {
                out.attach_audio(audio_track);
            }
            remote_tracks.push(track);
        }
        if let Some(ch) = &mut channel {
            if ch.tick(host)?
                && let Some(capture) = &capture
            {
                capture.request_keyframe();
            }
            if let Some(out) = &output {
                ch.request_video_refresh(out.refresh_requested());
            }
        }
        if let Some(c) = &mut capture {
            feedback.apply(c);
        }
        if let Some(c) = &mut capture && let Err(error) = c.check() {
            // Desktop Duplication can lose its device before the client's next WTS poll.
            // Preserve the negotiated tracks so a lock never tears down the login channel.
            #[cfg(windows)]
            if !init.test_source && !desk_windows::interactive_desktop() {
                drop(capture.take());
                if let Some(tracks) = &host_tracks { tracks.discard_pending(); }
                emit(json!({"type":"desktop_suspended"}));
            } else { return Err(error); }
            #[cfg(not(windows))]
            return Err(error);
        }
        if let Some(out) = &mut output {
            out.check()?;
        }
        if !ready_reported {
            if capture.as_ref().is_none_or(|c| !c.encoder_name().is_empty()) {
                let actual = capture.as_ref().map_or(initial, |c| c.effective_profile(initial));
                emit(json!({"type":"ready","backend":"libwebrtc","encoder":capture.as_ref().map(|c|c.encoder_name()),
                    "capture_source":capture.as_ref().map(|c|c.source_name()),"decoder":playback.name(),
                    "compatibility":capture.as_ref().is_some_and(|c|c.encoder_name()=="libopenh264") || playback.name()==Some("ffmpeg_h264"),
                    "profile":actual}));
                ready_reported = true;
            } else {
                ensure!(Instant::now() < capture_deadline, "No encoded desktop frame in startup probe");
            }
        }
        if !host {
            let shape = playback.shape.lock().unwrap();
            presentation.poll(playback.rendered.load(Ordering::Acquire), playback.display_epoch.load(Ordering::Acquire), *shape);
        }
        if last.0.elapsed() >= Duration::from_secs(1) {
            let report = pc.get_stats()?;
            let pair = report
                .candidate_pairs
                .iter()
                .find(|p| p.nominated && p.writable);
            let route = pair.and_then(|p| connection_stats::selected_route(
                p.priority, p.local_candidate_type, p.local_relay_protocol,
                &local_candidates.lock().unwrap(), &remote_candidates,
            ));
            let path = pair.map(|p| {
                if p.local_candidate_type == rtc::IceCandidateType::Relay { "relay" } else { "direct" }
            });
            if path.is_some() {
                relay = init.relay_only || path == Some("relay");
            }
            let frames = playback.rendered.load(Ordering::Acquire);
            let bytes: u64 = if host {
                report.outbound_rtp.iter().map(|s| s.bytes_sent).sum()
            } else {
                report.inbound_rtp.iter().map(|s| s.bytes_received).sum()
            };
            let elapsed = last.0.elapsed().as_secs_f64();
            let (w, h) = *playback.shape.lock().unwrap();
            let ice_rtt = pair
                .map(|p| p.current_round_trip_time_s * 1000.0)
                .filter(|ms| *ms > 0.);
            let data_rtt = channel
                .as_mut()
                .and_then(channel::DesktopChannel::sample_rtt);
            let video = report.inbound_rtp.iter().find(|r| r.kind == rtc::StreamKind::Video);
            let sample = video.map(|r| connection_stats::VideoSample {
                ssrc: r.ssrc, bytes: r.bytes_received, received: r.packets_received, lost: r.packets_lost,
            });
            let (video_kbps, loss_pct) = sample.map(|s| s.rates(previous_video, elapsed)).unwrap_or_default();
            previous_video = sample;
            let (gap_p95, gap_max) = playback.cadence.lock().unwrap().take();
            let mut stats = json!({"type":"stats","backend":"libwebrtc","path":path,"frames":frames,"decoded_frames":playback.decoded.load(Ordering::Relaxed),
                "present_gap_p95_ms":gap_p95,"present_gap_max_ms":gap_max,
                "verified_video_frames":playback.verified.load(Ordering::Relaxed),"damaged_video_frames":playback.damaged.load(Ordering::Relaxed),
                "video_damage_reason":*playback.damage_reason.lock().unwrap(),
                "ice_path":route.map(|r| r.path), "ice_protocol":route.and_then(|r| r.protocol),
                "video_kbps":video_kbps, "video_loss_pct":loss_pct,
                "control_transport": channel.as_ref().map(channel::DesktopChannel::transport),
                "control_fec_recovered": channel.as_ref().map(channel::DesktopChannel::recovered),
                "video_jitter_ms":video.map(|s|s.jitter_s*1000.0),
                "decode_ms":playback.take_decode_ms(),
                "width":w,"height":h,"audio_buffers":playback.audio.load(Ordering::Relaxed),"non_silent_audio_buffers":playback.non_silent.load(Ordering::Relaxed),
                "fps":frames.saturating_sub(last.1) as f64/elapsed,"kbps":bytes.saturating_sub(last.2) as f64*0.008/elapsed,
                "rtt_ms":ice_rtt.or(data_rtt), "rtt_source":if ice_rtt.is_some(){Some("ice")}else{data_rtt.map(|_|"data_channel")},
                "packets_received":report.inbound_rtp.iter().map(|r|u64::from(r.packets_received)).sum::<u64>(),
                "packets_lost":report.inbound_rtp.iter().map(|r|i64::from(r.packets_lost)).sum::<i64>()});
            if let Some(c) = &mut capture {
                stats["capture_buffers"] = feedback.captured.load(Ordering::Relaxed).into();
                stats["submitted_frames"] = feedback.submitted.load(Ordering::Relaxed).into();
                stats["encoded_frames"] = feedback.encoded.load(Ordering::Relaxed).into();
                stats["target_bps"] = feedback.allocation.load(Ordering::Relaxed).into();
                let mut progress = c.progress();
                progress["submitted_frames"] = feedback.submitted.load(Ordering::Relaxed).into();
                progress["sent_frames"] = feedback.encoded.load(Ordering::Relaxed).into();
                stats["pipeline"] = progress;
                c.set_relay(relay);
                let target = c.effective_profile(if relay { Profile::Low } else { requested });
                if target != c.profile {
                    c.set_profile(target)?;
                }
                if let Some((sw, sh, w, h)) = c.refresh()? {
                    emit(
                        json!({"type":"geometry","source_width":sw,"source_height":sh,"width":w,"height":h}),
                    );
                }
                if let Some((sw, sh, w, h)) = c.geometry() {
                    stats["source_width"] = sw.into();
                    stats["source_height"] = sh.into();
                    stats["width"] = w.into();
                    stats["height"] = h.into();
                }
                let (raw, encoded) = c.negotiated_caps();
                stats["profile"] = json!(c.profile);
                stats["video_limits"] = c.limit_stats();
                if !c.encoder_name().is_empty() { stats["encoder"] = json!(c.encoder_name()); }
                stats["encode_ms"] = json!(c.take_encode_ms());
                stats["startup_times"] = c.startup_times();
                if let Some(enabled) = c.qsv_low_latency() {
                    stats["qsv_low_latency"] = enabled.into();
                }
                stats["capture_source"] = json!(c.source_name());
                stats["capture_fps"] = json!(c.capture_fps());
                stats["capture_caps"] = json!(raw);
                stats["encoder_caps"] = json!(encoded);
                stats["compatibility"] = json!(c.encoder_name() == "libopenh264");
            } else {
                stats["decoder"] = json!(playback.name());
                stats["compatibility"] = json!(playback.name() == Some("ffmpeg_h264"));
                stats["decoder_caps"] = json!(playback.name().map(|n| if n == "d3d11va_h264" {
                    "video/x-raw(memory:D3D11Memory),format=NV12"
                } else {
                    "video/x-raw,format=I420"
                }));
            }
            emit(stats);
            last = (Instant::now(), frames, bytes);
        }
        let cmd = match commands.recv_timeout(Duration::from_millis(10)) {
            Ok(c) => c,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        match cmd["type"].as_str() {
            Some("close") => break,
            Some("pause_desktop") if host => {
                drop(capture.take());
                if let Some(tracks) = &host_tracks { tracks.discard_pending(); }
            }
            Some("resume_desktop") if host && capture.is_none() => {
                init.device = cmd["device"].as_str().map(str::to_owned);
                init.display_max_fps = cmd["max_fps"].as_u64().and_then(|v| u32::try_from(v).ok());
                let tracks = host_tracks.as_ref().context("Missing host media tracks")?;
                let resumed = tracks.capture(&init, if relay { Profile::Low } else { requested }, feedback.clone(), cmd["epoch"].as_u64())?;
                if peer_cursor_feedback {
                    resumed.enable_cursor_feedback();
                    emit(json!({"type":"cursor_feedback_enabled"}));
                }
                capture = Some(resumed);
            }
            Some("watch_frame") if !host => {
                presentation.arm(&cmd, playback.rendered.load(Ordering::Acquire))?
            }
            Some("ice") => {
                let candidate = cmd["candidate"].as_str().context("Missing ICE candidate")?;
                ensure!(candidate.len() < 8192, "ICE candidate too long");
                remote_candidates.observe(candidate);
                let c = rtc::IceCandidate {
                    candidate: candidate.to_string(),
                    sdp_mid: None,
                    sdp_mline_index: Some(u16::try_from(
                        cmd["mline"].as_u64().context("Invalid ICE m-line")?,
                    )?),
                };
                if remote_set {
                    pc.add_ice_candidate(&c)?;
                } else {
                    ensure!(queued.len() < 256, "Too many pending ICE candidates");
                    queued.push(c);
                }
            }
            Some("sdp") => {
                let kind = match (host, cmd["kind"].as_str()) {
                    (true, Some("answer")) => rtc::SdpType::Answer,
                    (false, Some("offer")) => rtc::SdpType::Offer,
                    _ => bail!("Unexpected remote SDP type"),
                };
                let sdp = cmd["sdp"].as_str().context("Missing SDP")?;
                ensure!(!remote_set && sdp.len() <= 262144, "Invalid remote SDP");
                for line in sdp.lines().filter(|s| s.starts_with("a=candidate:")) {
                    remote_candidates.observe(line);
                }
                if host {
                    check_video_answer(sdp)?;
                }
                // Unknown session attributes are ignored by previous releases.
                // Select the lane before applying the SDP can trigger DCEP delivery.
                let supports = sdp
                    .lines()
                    .take_while(|line| !line.starts_with("m="))
                    .any(|line| line == datagram::SDP_ATTRIBUTE);
                use_datagrams.store(supports, Ordering::Release);
                let cursor_feedback = sdp.lines().take_while(|line| !line.starts_with("m="))
                    .any(|line| line == crate::cursor_feedback::SDP_ATTRIBUTE);
                peer_cursor_feedback = cursor_feedback;
                if host {
                    let label = if supports { datagram::LABEL } else { "desktop" };
                    channel = Some(channel::DesktopChannel::new(
                        pc.create_data_channel(label)?,
                    )?);
                }
                pc.set_remote_description(&rtc::SessionDescription {
                    kind,
                    sdp: sdp.to_owned(),
                })?;
                remote_set = true;
                if cursor_feedback && let Some(c) = &capture {
                    c.enable_cursor_feedback();
                    emit(json!({"type":"cursor_feedback_enabled"}));
                }
                for c in queued.drain(..) {
                    pc.add_ice_candidate(&c)?;
                }
                if let Some(out) = &output {
                    out.enable_cursor_metadata(cursor_feedback);
                    let rx = pc
                        .transceivers()
                        .into_iter()
                        .find(|t| t.kind() == rtc::MediaKind::Video)
                        .context("Missing desktop video transceiver")?;
                    rx.set_codec_preferences(&[rtc::VideoCodec::H264])?;
                    let stamped = sdp.lines().take_while(|line| !line.starts_with("m="))
                        .any(|line| line == crate::codecs::PICTURE_STAMP_SDP);
                    let tf = out.video_transform(stamped);
                    rx.set_receiver_transform(&tf)?;
                    transform = Some(tf);
                    publish(pc.create_answer()?, "answer", cursor_feedback)?;
                }
            }
            Some("data") => {
                if let Err(e) = channel
                    .as_mut()
                    .context("Desktop data channel is closed")
                    .and_then(|c| c.send(cmd.get("payload").context("Missing payload")?))
                {
                    error(e);
                }
            }
            Some("quality") => {
                requested = serde_json::from_value(cmd["profile"].clone())?;
                if let Some(c) = &mut capture {
                    c.set_profile(if relay { Profile::Low } else { requested })?;
                    emit(json!({"type":"quality","profile":c.profile}));
                }
            }
            Some("cursor_motion") if host => {
                if let Some(c) = &capture { c.note_remote_pointer(); }
            }
            Some("display_rate") if host => {
                let max_fps: u32 = serde_json::from_value(cmd["max_fps"].clone())?;
                if let Some(c) = &capture { c.set_display_max_fps(max_fps); }
            }
            Some("video_limits") => {
                if let Err(e) = set_video_limits(&pc, capture.as_ref(), &cmd["limits"]) {
                    error(e);
                }
            }
            Some("monitor") => {
                let handle = overlay::monitor_handle(cmd["device"].as_str())?;
                capture
                    .as_mut()
                    .context("Only host selects monitor")?
                    .monitor(
                        i32::try_from(cmd["index"].as_i64().unwrap_or(-1))?,
                        handle,
                        cmd["epoch"].as_u64(),
                    )?;
            }
            Some("mute") => {
                let muted = cmd["muted"].as_bool().context("Missing mute state")?;
                playback.muted.store(muted, Ordering::Relaxed);
                emit(json!({"type":"mute","muted":muted}));
            }
            _ => error("Unknown media command"),
        }
    }
    drop(transform);
    Ok(())
}

/// Change the encoder after WebRTC accepts the same send ceiling for the video track.
fn set_video_limits(pc: &rtc::PeerConnection, capture: Option<&crate::streams::Capture>, value: &Value) -> Result<()> {
    let capture = capture.context("Only the host changes encoder limits")?;
    let limits = serde_json::from_value::<desk_stream_settings::VideoLimits>(value.clone())?
        .validate().map_err(anyhow::Error::msg)?;
    let tx = pc.transceivers().into_iter().find(|t| t.kind() == rtc::MediaKind::Video)
        .context("Missing desktop video sender")?;
    tx.set_send_bitrate(Some(150_000), Some(limits.bitrate_kbps() as i32 * 1000))?;
    capture.set_limits(limits);
    Ok(())
}

fn advertise_capabilities(sdp: &str, datagrams: bool, cursor: bool, stamped: bool) -> Result<String> {
    let pos = sdp.find("\nm=").context("Missing SDP media section")? + 1;
    let mut wire = sdp[..pos].to_owned();
    for (enabled, attribute) in [(datagrams, datagram::SDP_ATTRIBUTE), (cursor, crate::cursor_feedback::SDP_ATTRIBUTE), (stamped, crate::codecs::PICTURE_STAMP_SDP)] {
        if enabled { wire.push_str(attribute); wire.push_str("\r\n"); }
    }
    wire.push_str(&sdp[pos..]);
    Ok(wire)
}

/// The external encoder and decoder exchange H.264 access units. The native
/// transceiver API prioritizes codecs but can still negotiate a different one.
fn check_video_answer(sdp: &str) -> Result<()> {
    let mut sections = sdp.lines().skip_while(|line| !line.starts_with("m=video "));
    let line = sections.next().context("Missing video in SDP answer")?;
    let mut header = line.split_ascii_whitespace().skip(1);
    let port = header
        .next()
        .context("Missing video port")?
        .split('/')
        .next()
        .unwrap()
        .parse::<u16>()?;
    let first = header.nth(1).context("Missing video payload type")?;
    let section: Vec<_> = sections
        .take_while(|line| !line.starts_with("m="))
        .collect();
    ensure!(
        port != 0 || section.contains(&"a=bundle-only"),
        "Peer rejected desktop video"
    );
    let h264 = section
        .iter()
        .filter_map(|line| line.strip_prefix("a=rtpmap:"))
        .filter_map(|line| line.split_once(' '))
        .any(|(pt, codec)| pt == first && codec.trim().eq_ignore_ascii_case("H264/90000"));
    ensure!(h264, "The desktop video stream requires H.264");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_channel_parameters_and_sdp_capability() -> Result<()> {
        #[cfg(windows)]
        let _network = Winsock::start()?;
        let factory = factory()?;
        let config = rtc::RtcConfiguration {
            ice_transport_type: rtc::IceTransportsType::None,
            ..Default::default()
        };
        let pc = factory.create_peer_connection(&config, rtc::PeerConnectionObserver::new())?;
        let classic = channel::DesktopChannel::new(pc.create_data_channel("desktop")?)?;
        let datagrams = channel::DesktopChannel::new(pc.create_data_channel(datagram::LABEL)?)?;
        assert_eq!(classic.transport(), "sctp");
        assert_eq!(datagrams.transport(), "kcp-rs");
        let offer = pc.create_offer()?;
        let advertised = advertise_capabilities(&offer.sdp, true, true, true)?;
        assert!(advertised.lines().take_while(|l| !l.starts_with("m=")).any(|l| l == crate::codecs::PICTURE_STAMP_SDP));
        assert!(advertised.lines().take_while(|l| !l.starts_with("m=")).any(|l| l == crate::cursor_feedback::SDP_ATTRIBUTE));
        assert_eq!(advertise_capabilities(&offer.sdp, false, false, false)?, offer.sdp);
        assert!(
            advertised
                .lines()
                .take_while(|l| !l.starts_with("m="))
                .any(|l| l == datagram::SDP_ATTRIBUTE)
        );
        assert!(advertised.contains("m=application"));
        Ok(())
    }

    #[test]
    fn external_h264_requires_the_preferred_payload_to_match() {
        let answer = |formats: &str| {
            format!(
                "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\nm=video 9 UDP/TLS/RTP/SAVPF {formats}\r\na=rtpmap:96 VP8/90000\r\na=rtpmap:97 H264/90000\r\n"
            )
        };
        assert!(check_video_answer(&answer("97 96")).is_ok());
        assert!(check_video_answer(&answer("96 97")).is_err());
    }
}

// Native libwebrtc expects its Windows embedder to own Winsock for the lifetime
// of the networking thread. Without it UDP socket creation can fail with WSANOTINITIALISED.
#[cfg(windows)]
struct Winsock;
#[cfg(windows)]
impl Winsock {
    fn start() -> Result<Self> {
        use windows_sys::Win32::Networking::WinSock::{WSADATA, WSAStartup};
        let mut data = WSADATA::default();
        let rc = unsafe { WSAStartup(0x0202, &mut data) };
        ensure!(rc == 0, "WSAStartup failed: {rc}");
        Ok(Self)
    }
}
#[cfg(windows)]
impl Drop for Winsock {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Networking::WinSock::WSACleanup();
        }
    }
}
