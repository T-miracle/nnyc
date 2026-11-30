use super::DamagedPicture;
use crc32fast::Hasher;
use memchr::memmem;

const PICTURE_ID: &[u8; 16] = b"DeskStreamPicSeq";

// RTP may change Annex B start-code lengths or rewrite SPS. Only slice NALs
// describe the coded pixels, and their ordered contents survive repacketization.
fn nals(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut codes = memmem::find_iter(data, b"\0\0\x01").peekable();
    std::iter::from_fn(move || {
        loop {
            let start = codes.next()? + 3;
            let end = codes.peek().copied().unwrap_or(data.len());
            let nal = &data[start..end];
            if let Some(last) = nal.iter().rposition(|&byte| byte != 0) {
                return Some(&nal[..=last]);
            }
        }
    })
}

fn slice_nal(nal: &[u8]) -> bool {
    matches!(nal[0] & 31, 1..=5)
}

pub(super) fn stamp(data: &mut Vec<u8>, sequence: u32) {
    let mut hash = Hasher::new();
    for nal in nals(data).filter(|nal| slice_nal(nal)) {
        hash.update(nal);
    }
    // Hex contains no escaped start codes. Old receivers ignore this unregistered SEI.
    let payload = format!("{sequence:08x}{:08x}", hash.finalize());
    crate::cursor_feedback::insert_tag(data, PICTURE_ID, payload.as_bytes());
}

#[derive(Default)]
pub(super) struct References {
    next: Option<u32>,
    primed: bool,
    pub require_tag: bool,
}

impl References {
    pub fn tagged(&self) -> bool {
        self.next.is_some()
    }

    pub fn reset(&mut self) {
        self.primed = false;
    }

    /// A fresh IDR can restart numbering, including on encoder or display changes.
    /// Once this peer sends stamped pictures, a missing stamp is itself damage.
    pub fn check(&mut self, data: &[u8]) -> Result<(), DamagedPicture> {
        let mut stamp = None;
        let mut idr = false;
        let mut slices = false;
        let mut hash = Hasher::new();
        for nal in nals(data) {
            if slice_nal(nal) {
                slices = true;
                idr |= nal[0] & 31 == 5;
                if stamp.is_some() {
                    hash.update(nal);
                }
            } else if nal[0] & 31 == 6
                && nal.get(1) == Some(&5)
                && nal.get(3..19) == Some(PICTURE_ID)
            {
                if slices || stamp.is_some() || nal.get(2) != Some(&32) {
                    return Err(DamagedPicture("malformed_stamp"));
                }
                let tag = nal.get(19..35).ok_or(DamagedPicture("malformed_stamp"))?;
                let hex = std::str::from_utf8(tag).map_err(|_| DamagedPicture("malformed_stamp"))?;
                let packed = u64::from_str_radix(hex, 16).map_err(|_| DamagedPicture("malformed_stamp"))?;
                stamp = Some(((packed >> 32) as u32, packed as u32));
            }
        }
        if !slices {
            return if stamp.is_none() {
                Ok(())
            } else {
                Err(DamagedPicture("missing_slices"))
            };
        }
        if !idr && !self.primed {
            return Err(DamagedPicture("waiting_keyframe"));
        }
        if let Some((sequence, expected_crc)) = stamp {
            if hash.finalize() != expected_crc { return Err(DamagedPicture("slice_crc")); }
            if !idr && self.next != Some(sequence) { return Err(DamagedPicture("sequence_gap")); }
            self.next = Some(sequence.wrapping_add(1));
        } else if self.require_tag || self.next.is_some() {
            return Err(DamagedPicture("missing_stamp"));
        }
        self.primed = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(key: bool, sequence: u32) -> Vec<u8> {
        // Two slices, one of which ends in a valid emulation-prevention sequence.
        let header = if key { 0x65 } else { 0x41 };
        let mut unit = vec![
            0, 0, 1, header, 0x88, 0, 0, 3, 1, 0x80, 0, 0, 0, 1, header, 0x24,
        ];
        stamp(&mut unit, sequence);
        unit
    }

    #[test]
    fn start_codes_cursor_sei_and_sequence_wrap_do_not_invalidate_pictures() {
        let mut chain = References::default();
        let mut idr = picture(true, u32::MAX);
        crate::cursor_feedback::mark_display(&mut idr, 456);
        // Rebuild like an RTP depacketizer, normalizing every start code to four bytes.
        let normalized: Vec<u8> = nals(&idr)
            .flat_map(|n| [0, 0, 0, 1].into_iter().chain(n.iter().copied()))
            .collect();
        assert!(chain.check(&normalized).is_ok());
        assert!(chain.check(&picture(false, 0)).is_ok());
        assert!(chain.check(&picture(true, 0)).is_ok());
        assert!(chain.check(&picture(false, 1)).is_ok());
    }

    #[test]
    fn missing_slice_and_changed_byte_are_rejected_even_on_an_independent_picture() {
        let mut chain = References::default();
        let mut idr = picture(true, 0);
        *idr.last_mut().unwrap() ^= 1;
        assert_eq!(chain.check(&idr).unwrap_err().0, "slice_crc");
        let mut partial = picture(true, 0);
        partial.truncate(partial.len() - 6);
        assert!(chain.check(&partial).is_err());
        assert!(chain.check(&picture(true, 0)).is_ok());
    }

    #[test]
    fn legacy_host_can_stream_but_negotiated_or_previously_tagged_key_requires_stamp() {
        let legacy_idr = [0, 0, 1, 0x65, 0x88];
        let legacy_delta = [0, 0, 1, 0x41, 0x80];
        let mut chain = References::default();
        assert!(chain.check(&legacy_delta).is_err());
        assert!(chain.check(&legacy_idr).is_ok());
        assert!(chain.check(&legacy_delta).is_ok());
        assert!(!chain.tagged());
        chain.require_tag = true;
        assert!(chain.check(&legacy_idr).is_err());
        assert!(chain.check(&picture(true, 23)).is_ok());
        assert_eq!(chain.check(&picture(false, 25)).unwrap_err().0, "sequence_gap");
        chain.reset();
        assert!(chain.check(&legacy_idr).is_err());
        assert!(chain.check(&picture(true, 0)).is_ok());
    }
}
