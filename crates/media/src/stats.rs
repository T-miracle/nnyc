//! Measurements from the selected ICE transport, RTP streams and playback sink.
use crate::streams::{self, Playback};
use gst::prelude::*;
use serde_json::{Value, json};
use std::{net::IpAddr, sync::atomic::Ordering, time::Instant};

/// Ask Windows if the remote candidate is directly attached, including IPv6 addresses
/// and private VPN interfaces. Private address space alone does not establish this.
#[cfg(windows)]
fn on_link(s: &str) -> bool {
    use windows_sys::Win32::{NetworkManagement::IpHelper::*, Networking::WinSock::*};
    let (ip, scope) = s.split_once('%').unwrap_or((s, ""));
    let dest = match ip.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => SOCKADDR_INET {
            Ipv4: SOCKADDR_IN {
                sin_family: AF_INET,
                sin_addr: IN_ADDR {
                    S_un: IN_ADDR_0 {
                        S_addr: u32::from_ne_bytes(ip.octets()),
                    },
                },
                ..Default::default()
            },
        },
        Ok(IpAddr::V6(ip)) => SOCKADDR_INET {
            Ipv6: SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_addr: IN6_ADDR {
                    u: IN6_ADDR_0 { Byte: ip.octets() },
                },
                Anonymous: SOCKADDR_IN6_0 {
                    sin6_scope_id: scope.parse().unwrap_or(0),
                },
                ..Default::default()
            },
        },
        _ => return false,
    };
    let mut route = MIB_IPFORWARD_ROW2::default();
    let mut source = SOCKADDR_INET::default();
    unsafe {
        if GetBestRoute2(
            std::ptr::null(),
            0,
            std::ptr::null(),
            &dest,
            0,
            &mut route,
            &mut source,
        ) != 0
            || route.DestinationPrefix.PrefixLength == 0
        {
            return false;
        }
        match route.NextHop.si_family {
            AF_INET => route.NextHop.Ipv4.sin_addr.S_un.S_addr == 0,
            AF_INET6 => route.NextHop.Ipv6.sin6_addr.u.Byte == [0; 16],
            _ => false,
        }
    }
}

/// The non-Windows synthetic harness only labels an explicit loopback as local.
#[cfg(not(windows))]
fn on_link(s: &str) -> bool {
    match s.split('%').next().unwrap_or("").parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        _ => false,
    }
}

/// Follow transport → selected pair → candidate IDs from a completed WebRTC stats report.
fn path(report: &gst::StructureRef) -> &'static str {
    let selected = report
        .iter()
        .filter_map(|(_, v)| v.get::<gst::Structure>().ok())
        .find_map(|s| s.get::<String>("selected-candidate-pair-id").ok());
    let Some(pair) = selected.and_then(|id| report.get::<gst::Structure>(&id).ok()) else {
        return "unknown";
    };
    let candidate = |key: &str| -> Option<(String, String)> {
        let id = pair.get::<String>(key).ok()?;
        let c = report.get::<gst::Structure>(&id).ok()?;
        Some((c.get("candidate-type").ok()?, c.get("address").ok()?))
    };
    match (
        candidate("local-candidate-id"),
        candidate("remote-candidate-id"),
    ) {
        (Some((a, _)), Some((b, _))) if a.starts_with("relay") || b.starts_with("relay") => "relay",
        (Some((a, x)), Some((b, y)))
            if a == "host"
                && matches!(b.as_str(), "host" | "prflx" | "peer-reflexive")
                && (x == y || on_link(&y)) =>
        {
            "lan"
        }
        (Some(_), Some(_)) => "direct",
        _ => "unknown",
    }
}

/// Keep consecutive counter readings so rates have the same interval as the UI report.
pub struct Sampler {
    last: Instant,
    frames: u64,
    bytes: u64,
}
impl Default for Sampler {
    fn default() -> Self {
        Self {
            last: Instant::now(),
            frames: 0,
            bytes: 0,
        }
    }
}
impl Sampler {
    /// Read transport and sink counters from this worker's pipeline.
    pub fn read(
        &mut self,
        pipeline: &gst::Pipeline,
        rtc: &gst::Element,
        playback: &Playback,
    ) -> Value {
        let p = gst::Promise::new();
        rtc.emit_by_name::<()>("get-stats", &[&None::<gst::Pad>, &p]);
        let _ = p.wait();
        let stats = p.get_reply();
        let path = stats.map(path).unwrap_or("unknown");
        let mut rtt: Option<f64> = None;
        let mut bytes = 0u64;
        let mut lost = 0i64;
        let mut packets = 0u64;
        if let Some(report) = stats {
            for (_, v) in report.iter() {
                let Ok(row) = v.get::<gst::Structure>() else {
                    continue;
                };
                if let Ok(n) = row.get::<f64>("round-trip-time") {
                    rtt = Some(n * 1000.0);
                }
                let name = row.name().as_str();
                if name == "outbound-rtp" || name == "inbound-rtp" {
                    bytes += row
                        .get::<u64>("bytes-sent")
                        .or_else(|_| row.get("bytes-received"))
                        .unwrap_or(0);
                    packets += row.get::<u64>("packets-received").unwrap_or(0);
                    lost += row.get::<i64>("packets-lost").unwrap_or(0);
                }
            }
        }
        let sink = pipeline.by_name("picture");
        let (w, h) = sink
            .as_ref()
            .and_then(|s| streams::dimensions(s, "sink"))
            .unwrap_or((0, 0));
        let decoded = playback.video.load(Ordering::Relaxed);
        let frames = sink
            .as_ref()
            .and_then(|s| {
                s.property::<gst::Structure>("stats")
                    .get::<u64>("rendered")
                    .ok()
            })
            .unwrap_or(0);
        let now = Instant::now();
        let secs = (now - self.last).as_secs_f64().max(0.001);
        let fps = frames.saturating_sub(self.frames) as f64 / secs;
        let kbps = bytes.saturating_sub(self.bytes) as f64 * 8. / (secs * 1000.);
        self.last = now;
        self.frames = frames;
        self.bytes = bytes;
        json!({"type":"stats","path":path,"rtt_ms":rtt,"frames":frames,"decoded_frames":decoded,
            "audio_buffers":playback.audio.load(Ordering::Relaxed),
            "non_silent_audio_buffers":playback.non_silent.load(Ordering::Relaxed),"fps":fps,"kbps":kbps,
            "width":w,"height":h,"packets_received":packets,"packets_lost":lost})
    }
}
