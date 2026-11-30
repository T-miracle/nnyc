use reactor_webrtc::{IceCandidateType, RelayProtocol};

/// Only keep the attributes needed to label a nominated pair. Addresses and ports are unnecessary.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Candidate {
    priority: u32,
    kind: IceCandidateType,
    protocol: &'static str,
}

#[derive(Default)]
pub(super) struct Candidates(Vec<Candidate>);

impl Candidates {
    pub fn observe(&mut self, sdp_line: &str) {
        let Some(line) = sdp_line.trim_start_matches("a=").strip_prefix("candidate:") else {
            return;
        };
        let mut fields = line.split_ascii_whitespace();
        let Some(protocol) = fields.nth(2) else {
            return;
        };
        let protocol = if protocol.eq_ignore_ascii_case("udp") {
            "UDP"
        } else if protocol.eq_ignore_ascii_case("tcp") {
            "TCP"
        } else {
            return;
        };
        let Some(priority) = fields.next().and_then(|p| p.parse().ok()) else {
            return;
        };
        if fields.nth(2) != Some("typ") {
            return;
        }
        let kind = match fields.next() {
            Some("relay") => IceCandidateType::Relay,
            Some("host") => IceCandidateType::Host,
            Some("srflx") => IceCandidateType::Srflx,
            Some("prflx") => IceCandidateType::Prflx,
            _ => return,
        };
        let value = Candidate {
            priority,
            kind,
            protocol,
        };
        if self.0.len() < 256 && !self.0.contains(&value) {
            self.0.push(value);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Route {
    pub path: &'static str,
    pub protocol: Option<&'static str>,
}

/// The stats API reports the pair priority and local candidate type, including the local TURN leg.
/// RFC 8445 §6.1.2.3 packs both candidate priorities into that priority. If signaled candidates
/// don't uniquely explain the path (for example a peer-reflexive address), leave the label generic.
pub(super) fn selected_route(
    priority: u64,
    local_kind: IceCandidateType,
    relay: RelayProtocol,
    local: &Candidates,
    remote: &Candidates,
) -> Option<Route> {
    if local_kind == IceCandidateType::Relay {
        let protocol = match relay {
            RelayProtocol::Udp => Some("UDP"),
            RelayProtocol::Tcp => Some("TCP"),
            RelayProtocol::Tls => Some("TLS"),
            RelayProtocol::NotRelayed => None,
        };
        return Some(Route {
            path: "relay",
            protocol,
        });
    }
    let low = (priority >> 32) as u32;
    let high = (priority as u32) >> 1;
    let mut selected = None;
    for l in local.0.iter().filter(|c| c.kind == local_kind) {
        if l.priority != low && l.priority != high {
            continue;
        }
        let other = if l.priority == low { high } else { low };
        for r in remote
            .0
            .iter()
            .filter(|c| c.priority == other && c.protocol == l.protocol)
        {
            // A remote TURN candidate's ICE transport doesn't reveal its connection to TURN.
            let route = if r.kind == IceCandidateType::Relay {
                Route {
                    path: "relay",
                    protocol: None,
                }
            } else {
                Route {
                    path: "direct",
                    protocol: Some(l.protocol),
                }
            };
            if selected.is_some_and(|previous| previous != route) {
                return None;
            }
            selected = Some(route);
        }
    }
    selected
}

/// Sample one inbound video stream. Late RTP recovery can reduce the signed loss counter.
#[derive(Clone, Copy)]
pub(super) struct VideoSample {
    pub ssrc: u32,
    pub bytes: u64,
    pub received: u32,
    pub lost: i32,
}

impl VideoSample {
    pub fn rates(self, previous: Option<Self>, seconds: f64) -> (Option<f64>, Option<f64>) {
        let Some(old) = previous.filter(|s| s.ssrc == self.ssrc) else {
            return (None, None);
        };
        let (Some(bytes), Some(rx)) = (
            self.bytes.checked_sub(old.bytes),
            self.received.checked_sub(old.received),
        ) else {
            return (None, None);
        };
        let lost = (i64::from(self.lost) - i64::from(old.lost)).max(0) as f64;
        let total = f64::from(rx) + lost;
        (
            (seconds > 0.).then(|| bytes as f64 * 0.008 / seconds),
            (total > 0.).then(|| 100. * lost / total),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nominated_pair_describes_direct_and_either_turn_leg() {
        let mut local = Candidates::default();
        let mut remote = Candidates::default();
        local.observe("a=candidate:l 1 udp 90 192.0.2.1 1234 typ host");
        remote.observe("candidate:r 1 UDP 60 192.0.2.2 3456 typ host");
        remote.observe("candidate:t 1 udp 40 192.0.2.9 5432 typ relay");
        let route = |p: u64, r: &Candidates| {
            selected_route(
                (p << 32) + 181,
                IceCandidateType::Host,
                RelayProtocol::NotRelayed,
                &local,
                r,
            )
        };
        assert_eq!(
            route(60u64, &remote),
            Some(Route {
                path: "direct",
                protocol: Some("UDP")
            })
        );
        assert_eq!(
            route(40, &remote),
            Some(Route {
                path: "relay",
                protocol: None
            })
        );
        assert_eq!(route(30, &remote), None);
        remote.observe("candidate:ambiguous 1 udp 60 192.0.2.4 3210 typ relay");
        assert_eq!(route(60, &remote), None);
        assert_eq!(
            selected_route(
                0,
                IceCandidateType::Relay,
                RelayProtocol::Tcp,
                &local,
                &remote
            ),
            Some(Route {
                path: "relay",
                protocol: Some("TCP")
            })
        );
    }

    #[test]
    fn video_rates_use_only_current_interval_and_stream() {
        let base = VideoSample {
            ssrc: 1,
            bytes: 1000,
            received: 100,
            lost: 3,
        };
        let next = VideoSample {
            bytes: 11000,
            received: 199,
            lost: 4,
            ..base
        };
        assert_eq!(next.rates(Some(base), 0.5), (Some(160.), Some(1.)));
        assert_eq!(next.rates(Some(next), 1.), (Some(0.), None));
        assert_eq!(
            VideoSample {
                received: 201,
                lost: 2,
                ..next
            }
            .rates(Some(next), 1.)
            .1,
            Some(0.)
        );
        assert_eq!(
            VideoSample { ssrc: 5, ..next }.rates(Some(base), 1.),
            (None, None)
        );
    }
}
