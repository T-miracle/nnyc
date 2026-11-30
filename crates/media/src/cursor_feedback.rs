pub(crate) use desk_stream_settings::CursorShape;

// This UUID has no emulated start codes, nor do the nonzero shape identifiers.
pub(crate) const SEI_ID: [u8; 16] = [
    0xe4, 0x14, 0x9e, 0x78, 0x66, 0xbf, 0x43, 0x91, 0xab, 0x78, 0x9d, 0x82, 0x27, 0x43, 0xb4, 0xda,
];
pub(crate) const SDP_ATTRIBUTE: &str = "a=x-deskstream-cursor-sei:1";

pub(crate) const DISPLAY_SEI: [u8; 16] = *b"DeskStreamScreen";

pub(crate) fn mark_display(data: &mut Vec<u8>, epoch: u64) {
    // ASCII hex keeps the SEI payload free of emulated Annex-B start codes.
    insert_tag(data, &DISPLAY_SEI, format!("{epoch:016x}").as_bytes());
}

/// Insert user_data_unregistered before the first slice, following any AUD/SPS/PPS.
pub(crate) fn mark_access_unit(data: &mut Vec<u8>, shape: CursorShape) {
    insert_tag(data, &SEI_ID, &[shape as u8]);
}

pub(crate) fn insert_tag(data: &mut Vec<u8>, uuid: &[u8; 16], payload: &[u8]) {
    let mut offset = 0;
    while let Some(index) = data[offset..].windows(3).position(|b| b == [0, 0, 1]) {
        let start = offset + index;
        let header = start + 3;
        let Some(byte) = data.get(header) else { return };
        if matches!(byte & 0x1f, 1..=5) {
            let pos = if start > 0 && data[start - 1] == 0 {
                start - 1
            } else {
                start
            };
            let mut nal = Vec::with_capacity(24 + payload.len());
            nal.extend_from_slice(&[0, 0, 0, 1, 6, 5, (16 + payload.len()) as u8]);
            nal.extend_from_slice(uuid);
            nal.extend_from_slice(payload);
            nal.push(0x80);
            data.splice(pos..pos, nal);
            return;
        }
        offset = header + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codecs::Decoder;
    #[test]
    fn cursor_metadata_belongs_to_the_decoded_picture() -> anyhow::Result<()> {
        let (mut decoder, _) = Decoder::probe(true, 0)?;
        for shape in [Some(CursorShape::SizeWe), None, Some(CursorShape::Hand)] {
            let mut unit = include_bytes!("codecs/probe.h264").to_vec();
            let epoch = 0xdead_0000_0001_beefu64;
            mark_display(&mut unit, epoch);
            if let Some(shape) = shape {
                mark_access_unit(&mut unit, shape);
            }
            anyhow::ensure!(decoder.decode(&unit)?.is_some());
            assert_eq!(decoder.cursor_shape(), shape);
            assert_eq!(decoder.display_epoch(), Some(epoch));
        }
        Ok(())
    }
}
