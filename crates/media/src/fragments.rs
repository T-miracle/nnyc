//! A JSON-escaped clipboard record can exceed SCTP's negotiated message size.
//! Short input and file records stay on the single-message fast path.
use anyhow::{Context, Result, ensure};
use gst::glib;
use gst_webrtc::WebRTCDataChannel;
use serde_json::Value;

/// Two one-byte fields (index and count) precede every piece of a large record.
const CHUNK: usize = 24 * 1024;
const MAX: usize = 1024 * 1024;

/// Send the encoded application body as ordered, individually bounded SCTP messages.
pub fn send(channel: &WebRTCDataChannel, payload: &Value) -> Result<()> {
    let bytes = serde_json::to_vec(payload)?;
    ensure!(bytes.len() <= MAX, "Data message exceeds 1 MiB");
    let pieces = bytes.chunks(CHUNK);
    let total = u8::try_from(pieces.len())?;
    for (idx, piece) in pieces.enumerate() {
        let mut packet = Vec::with_capacity(2 + piece.len());
        packet.extend_from_slice(&[idx as u8, total]);
        packet.extend_from_slice(piece);
        channel.send_data_full(Some(&glib::Bytes::from_owned(packet)))?;
    }
    Ok(())
}

/// A reliable ordered channel carries at most one unfinished large record per sender.
#[derive(Default)]
pub struct Assembly {
    next: u8,
    count: u8,
    data: Vec<u8>,
}
impl Assembly {
    /// Return a parsed payload only after receiving all declared fragments in order.
    pub fn push(&mut self, packet: &[u8]) -> Result<Option<Value>> {
        let (header, body) = packet
            .split_at_checked(2)
            .context("Incomplete data fragment")?;
        let (idx, count) = (header[0], header[1]);
        ensure!(
            (1..=MAX.div_ceil(CHUNK) as u8).contains(&count)
                && idx < count
                && !body.is_empty()
                && body.len() <= CHUNK,
            "Invalid data fragment"
        );
        if idx == 0 {
            self.next = 0;
            self.count = count;
            self.data.clear();
        }
        ensure!(
            idx == self.next && count == self.count && self.data.len() + body.len() <= MAX,
            "Invalid data fragment sequence"
        );
        self.data.extend_from_slice(body);
        self.next += 1;
        if self.next == self.count {
            let finished = std::mem::take(self);
            return Ok(Some(serde_json::from_slice(&finished.data)?));
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_record_can_restart_at_index_zero() {
        let mut assembly = Assembly::default();
        assert!(assembly.push(&[0, 2, b'{']).unwrap().is_none());
        assert!(assembly.push(&[2, 3, b'}']).is_err());
        assert_eq!(
            assembly.push(&[0, 1, b'4', b'2']).unwrap(),
            Some(Value::from(42))
        );
    }

    #[test]
    fn reconstructs_utf8_across_a_codepoint_boundary() {
        let mut assembly = Assembly::default();
        let encoded = serde_json::to_vec("中").unwrap();
        let a = [&[0, 2][..], &encoded[..2]].concat();
        let b = [&[1, 2][..], &encoded[2..]].concat();
        assert!(assembly.push(&a).unwrap().is_none());
        assert_eq!(assembly.push(&b).unwrap(), Some(Value::from("中")));
    }
}
