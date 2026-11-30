use super::datagram;
use crate::{
    emit,
    fragments::{Assembly, CHUNK, MAX},
};
use anyhow::{Context, Result, ensure};
use reactor_webrtc::{DataChannel, DataChannelState};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, Ordering},
    mpsc::{self, Receiver, TrySendError},
};
use std::time::{Duration, Instant};

// Sequence zero belongs to out-of-band frame recovery. Even legacy peers respond
// with pong(0), which cannot complete an ordinary positive-sequence RTT sample.
const REFRESH_PING: &[u8] = br#"{"kind":"ping","seq":0,"refresh_video":true}"#;
const DATAGRAM_BUFFER_LIMIT: u64 = 512 * 1024;

fn received_pong(clock: &mut crate::Heartbeat, seq: u64) {
    if let Some((expected, sent)) = clock.inflight
        && seq != 0
        && seq == expected
    {
        clock.rtt_ms = Some(sent.elapsed().as_secs_f64() * 1000.0);
        clock.inflight = None;
    }
}

/// A session has exactly one active control path. Old peers negotiate standard SCTP.
pub struct DesktopChannel {
    channel: DataChannel,
    state: Arc<AtomicU8>,
    last_state: u8,
    incoming: Receiver<(bool, Vec<u8>)>,
    overflow: Arc<AtomicBool>,
    assembly: Assembly,
    lane: Option<datagram::Lane>,
    epoch: Instant,
    heartbeat: crate::Heartbeat,
    refresh_limit: crate::VideoRefreshLimit,
}

impl DesktopChannel {
    pub fn new(channel: DataChannel) -> Result<Self> {
        let datagrams = channel.label() == datagram::LABEL;
        ensure!(
            if datagrams {
                !channel.ordered() && !channel.reliable()
            } else {
                channel.label() == "desktop" && channel.ordered() && channel.reliable()
            },
            "Unexpected desktop channel parameters"
        );
        let state = Arc::new(AtomicU8::new(0));
        let (tx, incoming) = mpsc::sync_channel(512);
        let overflow = Arc::new(AtomicBool::new(false));
        let lost = overflow.clone();
        channel.on_message(move |bytes, binary| {
            let max = if datagrams {
                datagram::MAX_PACKET
            } else if binary {
                CHUNK + 2
            } else {
                48 * 1024
            };
            if bytes.len() > max {
                lost.store(true, Ordering::Release);
                return;
            }
            if let Err(TrySendError::Full(_)) = tx.try_send((binary, bytes.to_vec()))
                && !datagrams
            {
                lost.store(true, Ordering::Release);
            }
        });
        let opened = state.clone();
        channel.on_open(move || {
            opened.fetch_max(1, Ordering::Release);
        });
        let closed = state.clone();
        channel.on_close(move || {
            closed.store(2, Ordering::Release);
        });
        match channel.state() {
            DataChannelState::Open => {
                state.fetch_max(1, Ordering::Release);
            }
            DataChannelState::Closed => state.store(2, Ordering::Release),
            _ => {}
        }
        Ok(Self {
            channel,
            state,
            last_state: 0,
            incoming,
            overflow,
            assembly: Default::default(),
            lane: if datagrams {
                Some(datagram::Lane::new()?)
            } else {
                None
            },
            epoch: Instant::now(),
            heartbeat: Default::default(),
            refresh_limit: Default::default(),
        })
    }

    /// Hosts may service a refresh request carried on a desktop-channel ping.
    pub fn tick(&mut self, host: bool) -> Result<bool> {
        let state = self.state.load(Ordering::Acquire);
        if state != self.last_state {
            self.last_state = state;
            emit(json!({"type":"channel","open":state == 1}));
        }
        ensure!(
            !self.overflow.load(Ordering::Acquire),
            "Desktop channel receive limit exceeded"
        );
        if state != 1 {
            return Ok(false);
        }
        let mut refresh = false;
        while let Ok((binary, bytes)) = self.incoming.try_recv() {
            if let Some(lane) = &mut self.lane {
                ensure!(binary, "Expected a binary control datagram");
                lane.input(&bytes)?;
                continue;
            }
            if binary {
                if let Some(payload) = self.assembly.push(&bytes)? {
                    emit(json!({"type":"data","payload":payload}));
                }
            } else {
                refresh |= self.record(serde_json::from_slice(&bytes)?)?;
            }
        }
        if self.lane.is_some() {
            while let Some(record) = self.lane.as_mut().unwrap().receive()? {
                refresh |= self.record(record)?;
            }
            let packets = self
                .lane
                .as_mut()
                .unwrap()
                .poll(self.epoch.elapsed().as_millis() as u32)?;
            for packet in packets {
                // A saturated SCTP association acts like a lossy link to KCP.
                if self.channel.buffered_amount() < DATAGRAM_BUFFER_LIMIT {
                    let _ = self.channel.send(&packet, true);
                }
            }
        }
        Ok(host && self.refresh_limit.allow(refresh, Instant::now()))
    }

    pub fn transport(&self) -> &'static str {
        if self.lane.is_some() {
            "kcp-rs"
        } else {
            "sctp"
        }
    }
    pub fn recovered(&self) -> u64 {
        self.lane.as_ref().map_or(0, |lane| lane.recovered)
    }

    fn send_record(&mut self, bytes: &[u8]) -> Result<()> {
        if let Some(lane) = &mut self.lane {
            lane.send(bytes)
        } else {
            Ok(self.channel.send(bytes, false)?)
        }
    }

    fn record(&mut self, record: Value) -> Result<bool> {
        match record["kind"].as_str() {
            Some("data") => emit(
                json!({"type":"data","payload":record.get("payload").context("Missing desktop payload")?}),
            ),
            Some("ping") => {
                let seq = record["seq"].as_u64().context("Invalid desktop ping")?;
                self.send_record(&serde_json::to_vec(&json!({"kind":"pong","seq":seq}))?)?;
                return Ok(crate::is_video_refresh_ping(&record));
            }
            Some("pong") => {
                if let Some(seq) = record["seq"].as_u64() {
                    received_pong(&mut self.heartbeat, seq);
                }
            }
            _ => anyhow::bail!("Unknown desktop data record"),
        }
        Ok(false)
    }
    /// Retry through quiet desktops and lost IDRs until the decoder confirms a clean one.
    pub fn request_video_refresh(&mut self, pending: bool) {
        if self.channel.state() == DataChannelState::Open && self.refresh_limit.allow(pending, Instant::now()) {
            let _ = self.send_record(REFRESH_PING);
        }
    }

    /// Sample the ordered desktop channel when ICE has no positive RTT sample.
    pub fn sample_rtt(&mut self) -> Option<f64> {
        if self.channel.state() != DataChannelState::Open {
            return None;
        }
        let clock = &mut self.heartbeat;
        if clock
            .inflight
            .is_none_or(|(_, sent)| sent.elapsed() > Duration::from_secs(5))
        {
            if clock.inflight.is_some() {
                clock.rtt_ms = None;
            }
            clock.serial = clock.serial.wrapping_add(1).max(1);
            let ping = json!({"kind":"ping","seq":clock.serial}).to_string();
            let seq = clock.serial;
            if self.send_record(ping.as_bytes()).is_ok() {
                self.heartbeat.inflight = Some((seq, Instant::now()));
            }
        }
        self.heartbeat.rtt_ms
    }

    pub fn send(&mut self, body: &Value) -> Result<()> {
        ensure!(
            self.channel.state() == DataChannelState::Open,
            "Desktop data channel is closed"
        );
        let buffered = self.channel.buffered_amount();
        ensure!(
            buffered <= 2 * 1024 * 1024,
            "Desktop data channel buffer full"
        );
        let wire = serde_json::to_vec(&json!({"kind":"data","payload":body}))?;
        ensure!(wire.len() <= MAX, "Data message exceeds 1 MiB");
        if let Some(lane) = &mut self.lane {
            if buffered < DATAGRAM_BUFFER_LIMIT
                && matches!(
                    body["op"].as_str(),
                    Some("point" | "button" | "wheel" | "key" | "release")
                )
            {
                lane.send_input(&wire, self.epoch.elapsed().as_millis() as u32)?;
            } else {
                lane.send(&wire)?;
            }
        } else if wire.len() <= 48 * 1024 {
            self.channel.send(&wire, false)?;
        } else {
            let body = serde_json::to_vec(body)?;
            let pieces = body.chunks(24 * 1024);
            let count = u8::try_from(pieces.len())?;
            for (index, bytes) in pieces.enumerate() {
                let mut packet = vec![index as u8, count];
                packet.extend_from_slice(bytes);
                self.channel.send(&packet, true)?;
            }
        }
        Ok(())
    }
}

impl Drop for DesktopChannel {
    fn drop(&mut self) {
        self.channel.close(Duration::ZERO);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_reply_interleaved_with_heartbeat_does_not_complete_rtt() {
        let ping: Value = serde_json::from_slice(REFRESH_PING).unwrap();
        assert!(crate::is_video_refresh_ping(&ping));
        let mut clock = crate::Heartbeat {
            inflight: Some((13, Instant::now() - Duration::from_millis(7))),
            ..Default::default()
        };
        received_pong(&mut clock, ping["seq"].as_u64().unwrap());
        received_pong(&mut clock, 12);
        assert!(clock.rtt_ms.is_none() && clock.inflight.is_some());
        received_pong(&mut clock, 13);
        assert!(clock.rtt_ms.unwrap() >= 7.0 && clock.inflight.is_none());
    }
}
