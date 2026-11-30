//! One process owns one authenticated desktop session. Stdio carries signalling and
//! application messages, while all media and application traffic use native WebRTC.
mod audio_device;
mod codecs;
mod cursor_feedback;
mod desktop_capture;
#[cfg(windows)]
mod firewall;
mod fragments;
mod native;
#[cfg(feature = "optical-check")]
mod optical;
mod overlay;
mod presentation;
mod streams;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use streams::Profile;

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
    display_max_fps: Option<u32>,
    ice_servers: Vec<IceServer>,
    relay_only: bool,
    test_source: bool,
    /// Negotiate the ordinary encrypted session before the console has a capturable desktop.
    desktop_paused: bool,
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

// Sequence zero is reserved for a video refresh. Older peers simply return pong 0.
const VIDEO_REFRESH_INTERVAL: Duration = Duration::from_millis(500);

fn is_video_refresh_ping(record: &Value) -> bool {
    record["kind"] == "ping"
        && record["seq"].as_u64() == Some(0)
        && record["refresh_video"].as_bool() == Some(true)
}

#[derive(Default)]
struct VideoRefreshLimit(Option<Instant>);

impl VideoRefreshLimit {
    fn allow(&mut self, requested: bool, now: Instant) -> bool {
        if !requested || self
            .0
            .is_some_and(|last| now.duration_since(last) < VIDEO_REFRESH_INTERVAL)
        {
            return false;
        }
        self.0 = Some(now);
        true
    }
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

fn run() -> Result<()> {
    let fixed_role = match std::env::args().nth(1).as_deref() {
        #[cfg(windows)]
        Some("firewall-check") => {
            let target = std::env::args_os().nth(2).map(std::path::PathBuf::from);
            let status = firewall::report(target.as_deref());
            let permitted = status["permit"] == true;
            emit(status);
            if !permitted {
                std::process::exit(2);
            }
            return Ok(());
        }
        Some("check-runtime") => {
            let _factory = native::factory()?;
            let decoder = codecs::Decoder::probe(false, 0)?.1;
            emit(json!({"type":"runtime_checked","decoder":decoder,"backend":"libwebrtc"}));
            return Ok(());
        }
        Some("host") => Some(true),
        Some("viewer") => Some(false),
        Some("standby") => None,
        _ => bail!("Usage: desk-media host|viewer|standby|check-runtime"),
    };
    overlay::init_dpi();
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
    let warm_role = std::env::args().nth(2);
    let prepared = match (fixed_role, warm_role.as_deref()) {
        (None, Some(role @ ("warm-viewer" | "warm-host"))) => native::Prepared::new(role == "warm-viewer", false).ok(),
        _ => None,
    };
    let init = rx.recv().context("Expected init")?;
    ensure!(init["type"] == "init", "First command must be init");
    let host = match (fixed_role, init["role"].as_str()) {
        (Some(host), _) => host,
        (None, Some("host")) => true,
        (None, Some("viewer")) => false,
        _ => bail!("Standby worker requires a session role"),
    };
    let init: Init = serde_json::from_value(init)?;
    #[cfg(windows)]
    let policy = thread::spawn(|| firewall::report(None));
    let prepared = match prepared {
        Some(p) => Ok(p),
        None => native::Prepared::new(!host, init.force_software),
    };
    #[cfg(windows)]
    {
        let status = policy.join().map_err(|_| anyhow::anyhow!("Windows network policy check stopped"))?;
        if status["permit"] != true {
            emit(
                json!({"type":"startup_blocked","message":status["message"],"elapsed_ms":status["elapsed_ms"]}),
            );
            return Ok(());
        }
    }
    native::run(host, init, rx, prepared?)
}

fn main() {
    if let Err(e) = run() {
        error(format!("{e:#}"));
        std::process::exit(1);
    }
}

#[cfg(test)]
mod video_refresh_tests {
    use super::*;

    #[test]
    fn refresh_requires_the_reserved_ping_and_is_rate_limited() {
        assert!(is_video_refresh_ping(
            &json!({"kind":"ping","seq":0,"refresh_video":true})
        ));
        for record in [
            json!({"kind":"ping","seq":1,"refresh_video":true}),
            json!({"kind":"ping","seq":0}),
            json!({"kind":"pong","seq":0,"refresh_video":true}),
            json!({"kind":"ping","seq":0,"refresh_video":"true"}),
        ] {
            assert!(!is_video_refresh_ping(&record));
        }
        let t = Instant::now();
        let mut limit = VideoRefreshLimit::default();
        assert!(!limit.allow(false, t));
        assert!(limit.allow(true, t));
        assert!(!limit.allow(true, t + VIDEO_REFRESH_INTERVAL - Duration::from_millis(1)));
        // A quiet desktop sends no more deltas. A lost repair must still cause a retry.
        assert!(limit.allow(true, t + VIDEO_REFRESH_INTERVAL));
        assert!(!limit.allow(false, t + 2 * VIDEO_REFRESH_INTERVAL));
    }
}
