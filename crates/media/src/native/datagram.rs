//! Ordered desktop records over an unordered, zero-retransmit WebRTC data
//! channel. DTLS authenticates the connection. KCP repairs missing segments;
//! systematic Reed–Solomon shards can recover data before a retransmission.
use crate::fragments::{Assembly, CHUNK, MAX};
use anyhow::{Context, Result, ensure};
use kcp::Kcp;
use reed_solomon_erasure::galois_8::ReedSolomon;
use serde_json::Value;
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, Mutex},
};

pub const LABEL: &str = "deskstream-kcp-rs-v1";
pub const SDP_ATTRIBUTE: &str = "a=x-deskstream-control:kcp-rs-v1";
const CONVERSATION: u32 = 0x44534331;
const MTU: usize = 1050;
const DATA: usize = 4;
const PARITY: usize = 2;
const HEADER: usize = 6;
pub const MAX_PACKET: usize = HEADER + 2 + MTU;
const ACK: u8 = 255;

#[derive(Clone, Default)]
struct PacketOutput(Arc<Mutex<Vec<Vec<u8>>>>);
impl io::Write for PacketOutput {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().push(data.to_vec());
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Group {
    id: u32,
    count: usize,
    width: usize,
    shards: [Option<Vec<u8>>; DATA + PARITY],
    delivered: u8,
}

pub struct Lane {
    kcp: Kcp<PacketOutput>,
    outgoing: PacketOutput,
    rs: ReedSolomon,
    group: u32,
    received: VecDeque<Group>,
    assembly: Assembly,
    pub recovered: u64,
}

fn packet(id: u32, index: u8, count: usize, bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(HEADER + bytes.len());
    result.extend_from_slice(&id.to_le_bytes());
    result.extend_from_slice(&[index, count as u8]);
    result.extend_from_slice(bytes);
    result
}

// KCP can coalesce multiple segments in one datagram. Pure ACK/window updates
// are self-healing and should not consume parity bandwidth.
fn contains_data(mut bytes: &[u8]) -> bool {
    while bytes.len() >= 24 {
        if bytes[4] == 81 {
            return true;
        } // IKCP_CMD_PUSH
        let length = u32::from_le_bytes(bytes[20..24].try_into().unwrap()) as usize;
        let Some(rest) = bytes.get(24usize.saturating_add(length)..) else {
            break;
        };
        bytes = rest;
    }
    false
}

impl Lane {
    pub fn new() -> Result<Self> {
        let outgoing = PacketOutput::default();
        let mut kcp = Kcp::new(CONVERSATION, outgoing.clone());
        kcp.set_mtu(MTU)?;
        kcp.set_wndsize(256, 256);
        // The native SCTP association already controls the datagram send window.
        kcp.set_nodelay(true, 10, 2, true);
        Ok(Self {
            kcp,
            outgoing,
            rs: ReedSolomon::new(DATA, PARITY)?,
            group: 0,
            received: VecDeque::new(),
            assembly: Default::default(),
            recovered: 0,
        })
    }

    pub fn send(&mut self, record: &[u8]) -> Result<()> {
        ensure!(
            !record.is_empty() && record.len() <= MAX,
            "Desktop record outside size limit"
        );
        let count = record.len().div_ceil(CHUNK);
        let needed = record.len().div_ceil(MTU - 24) + 2 * count;
        ensure!(
            self.kcp.wait_snd() + needed <= 2304,
            "Desktop send queue full"
        );
        for (i, bytes) in record.chunks(CHUNK).enumerate() {
            let mut fragment = Vec::with_capacity(bytes.len() + 2);
            fragment.extend_from_slice(&[i as u8, count as u8]);
            fragment.extend_from_slice(bytes);
            self.kcp.send(&fragment)?;
        }
        Ok(())
    }

    /// Flush on input arrival. KCP still assigns sequence numbers, honors its send window
    /// and retransmits through the usual timer; the regular pump encodes all outgoing FEC.
    pub fn send_input(&mut self, record: &[u8], now_ms: u32) -> Result<()> {
        self.send(record)?;
        self.kcp.update(now_ms)?;
        self.kcp.flush()?;
        Ok(())
    }

    pub fn poll(&mut self, now_ms: u32) -> Result<Vec<Vec<u8>>> {
        self.kcp.update(now_ms)?;
        ensure!(
            !self.kcp.is_dead_link(),
            "Desktop datagram peer stopped acknowledging"
        );
        let packets = std::mem::take(&mut *self.outgoing.0.lock().unwrap());
        let (data, acks): (Vec<_>, _) = packets.into_iter().partition(|p| contains_data(p));
        let mut result: Vec<_> = acks.iter().map(|p| packet(0, ACK, 0, p)).collect();
        // A short burst is encoded immediately. Never wait for the next keypress.
        for group in data.chunks(DATA) {
            let width = 2 + group.iter().map(Vec::len).max().unwrap();
            let mut shards = vec![vec![0; width]; DATA + PARITY];
            for (i, bytes) in group.iter().enumerate() {
                shards[i][..2].copy_from_slice(&(bytes.len() as u16).to_le_bytes());
                shards[i][2..2 + bytes.len()].copy_from_slice(bytes);
                result.push(packet(self.group, i as u8, group.len(), &shards[i]));
            }
            self.rs.encode(&mut shards)?;
            let redundancy = if group.len() <= 2 { 1 } else { PARITY };
            for (i, shard) in shards[DATA..DATA + redundancy].iter().enumerate() {
                result.push(packet(self.group, (DATA + i) as u8, group.len(), shard));
            }
            self.group = self.group.wrapping_add(1);
        }
        Ok(result)
    }

    pub fn input(&mut self, bytes: &[u8]) -> Result<()> {
        ensure!(
            (HEADER + 1..=MAX_PACKET).contains(&bytes.len()),
            "Invalid desktop datagram"
        );
        let id = u32::from_le_bytes(bytes[..4].try_into()?);
        let index = bytes[4] as usize;
        let count = bytes[5] as usize;
        let payload = &bytes[HEADER..];
        if index == ACK as usize {
            ensure!(
                count == 0 && payload.len() <= MTU,
                "Invalid control datagram"
            );
            self.kcp.input(payload)?;
            return Ok(());
        }
        ensure!(
            (1..=DATA).contains(&count)
                && (index < count || (DATA..DATA + PARITY).contains(&index))
                && payload.len() >= 26,
            "Invalid FEC shard"
        );
        let pos = match self.received.iter().position(|g| g.id == id) {
            Some(pos) => pos,
            None => {
                if self.received.len() == 64 {
                    self.received.pop_front();
                }
                let width = payload.len();
                self.received.push_back(Group {
                    id,
                    count,
                    width,
                    delivered: 0,
                    shards: std::array::from_fn(|i| {
                        (count..DATA).contains(&i).then(|| vec![0; width])
                    }),
                });
                self.received.len() - 1
            }
        };
        let g = &mut self.received[pos];
        ensure!(
            count == g.count && payload.len() == g.width,
            "Inconsistent FEC group"
        );
        if g.shards[index].is_some() {
            return Ok(());
        }
        g.shards[index] = Some(payload.to_vec());
        if g.shards[..count].iter().any(Option::is_none)
            && g.shards.iter().filter(|s| s.is_some()).count() >= DATA
        {
            self.recovered += g.shards[..count].iter().filter(|s| s.is_none()).count() as u64;
            self.rs.reconstruct_data(&mut g.shards)?;
        }
        for (i, shard) in g.shards[..count].iter().enumerate() {
            if g.delivered & (1 << i) == 0
                && let Some(shard) = shard
            {
                let len = u16::from_le_bytes(shard[..2].try_into()?) as usize;
                ensure!((24..=MTU).contains(&len), "Invalid KCP segment size");
                self.kcp
                    .input(shard.get(2..2 + len).context("Truncated KCP shard")?)?;
                g.delivered |= 1 << i;
            }
        }
        Ok(())
    }

    pub fn receive(&mut self) -> Result<Option<Value>> {
        while let Ok(size) = self.kcp.peeksize() {
            ensure!(
                (2..=CHUNK + 2).contains(&size),
                "Invalid desktop fragment size"
            );
            let mut bytes = vec![0; size];
            let used = self.kcp.recv(&mut bytes)?;
            if let Some(message) = self.assembly.push(&bytes[..used])? {
                return Ok(Some(message));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn interactive_data_leaves_on_the_next_pump_at_every_kcp_clock_phase() -> Result<()> {
        let mut waits = Vec::new();
        for phase in 1..=10 {
            let (mut tx, mut rx) = (Lane::new()?, Lane::new()?);
            assert!(tx.poll(0)?.is_empty());
            let body = json!({"kind":"data","payload":{"op":"point","x":0.5,"y":0.5}});
            tx.send_input(&serde_json::to_vec(&body)?, phase)?;
            // Commands wake the sender immediately. The next periodic flush is due at 10 ms.
            for now in [phase, 10] {
                for packet in tx.poll(now)? {
                    rx.input(&packet)?;
                }
                if let Some(received) = rx.receive()? {
                    assert_eq!(received, body);
                    waits.push(now - phase);
                    break;
                }
            }
        }
        assert_eq!(waits, [0; 10], "extra milliseconds in the KCP send queue");
        Ok(())
    }

    #[test]
    fn two_missing_shards_recover_without_waiting_for_retransmit() -> Result<()> {
        let (mut tx, mut rx) = (Lane::new()?, Lane::new()?);
        let record = json!({"text":"abcdef".repeat(610)});
        tx.send(&serde_json::to_vec(&record)?)?;
        let burst = tx.poll(0)?;
        assert_eq!(burst.len(), DATA + PARITY);
        for i in [3, 2, 4, 5, 2, 5] {
            rx.input(&burst[i])?;
        }
        assert_eq!(rx.recovered, 2);
        assert_eq!(rx.receive()?, Some(record));
        assert_eq!(rx.receive()?, None);
        Ok(())
    }

    #[test]
    fn kcp_retransmits_after_unrecoverable_loss_and_restores_record_order() -> Result<()> {
        let (mut tx, mut rx) = (Lane::new()?, Lane::new()?);
        let expected = [
            json!({"clipboard":"中🦀文".repeat(12000)}),
            json!({"op":"button","button":"left","down":true}),
            json!({"op":"point","x":0.9,"y":0.4}),
            json!({"op":"button","button":"left","down":false}),
            json!({"key":"release"}),
        ];
        tx.send(&serde_json::to_vec(&expected[0])?)?;
        // Interactive flushes must keep the earlier fragmented transfer ahead of a drag,
        // even if its first data and parity shards are lost.
        for message in &expected[1..] {
            tx.send_input(&serde_json::to_vec(message)?, 0)?;
        }
        let mut records = Vec::new();
        for now in (0..8000).step_by(10) {
            for p in tx.poll(now)?.iter().rev() {
                if now == 0 && p[..4] == 0u32.to_le_bytes() {
                    continue;
                }
                rx.input(p)?;
            }
            for ack in rx.poll(now)? {
                tx.input(&ack)?;
            }
            while let Some(message) = rx.receive()? {
                records.push(message);
            }
            if now == 0 {
                assert!(records.is_empty());
            }
            if records.len() == expected.len() {
                break;
            }
        }
        assert_eq!(records, expected);
        Ok(())
    }

    #[test]
    fn one_keypress_can_be_recovered_from_parity_alone() -> Result<()> {
        let (mut tx, mut rx) = (Lane::new()?, Lane::new()?);
        tx.send(b"42")?;
        let burst = tx.poll(0)?;
        assert_eq!(burst.len(), 2);
        rx.input(&burst[1])?;
        assert_eq!(rx.receive()?, Some(json!(42)));
        rx.input(&burst[0])?;
        assert_eq!(rx.receive()?, None);
        Ok(())
    }

    #[test]
    fn rejects_invalid_shards_and_applies_backpressure_before_enqueuing() -> Result<()> {
        let mut lane = Lane::new()?;
        assert!(lane.input(&[0; 3]).is_err());
        assert!(lane.input(&[0; MAX_PACKET + 1]).is_err());
        assert!(lane.input(&packet(0, 6, DATA, &[0; 32])).is_err());
        let record = vec![b'a'; MAX];
        lane.send(&record)?;
        lane.send(&record)?;
        let queued = lane.kcp.wait_snd();
        assert!(lane.send(&record).is_err());
        assert_eq!(lane.kcp.wait_snd(), queued);
        Ok(())
    }
}
