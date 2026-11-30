use super::*;
use anyhow::{Context, ensure};

pub(super) struct Control {
    applied: Instant,
    ceiling: u32,
    pending: Option<Pending>,
}

impl Control {
    pub fn new(ceiling: u32) -> Self {
        Self {
            applied: Instant::now(),
            ceiling,
            pending: None,
        }
    }

    /// Keep encoding with the current driver until an updated stream has an IDR.
    pub fn update(
        &mut self,
        enc: &mut ActiveEncoder,
        frame: &Frame,
        cursor: Option<CursorShape>,
        target: u32,
        ceiling: u32,
    ) -> Result<Option<Packet>> {
        let changed = std::mem::replace(&mut self.ceiling, ceiling) != ceiling;
        if self.pending.as_ref().is_some_and(|p| p.kbps > ceiling) {
            self.pending = None;
        }
        if self.pending.is_none() {
            let elapsed = self.applied.elapsed();
            if (!changed && elapsed < Duration::from_secs(2))
                || !bitrate_needs_update(enc.kbps, target, ceiling, elapsed)
            {
                return Ok(None);
            }
            self.applied = Instant::now();
            // NVENC dynamic bitrate depends on the driver. Apply explicit user
            // ceilings at open on that backend, even on older cards.
            // QSV Reset may reject an increased VBV allocation and leave the
            // active codec unusable. Prime its replacement while the old stream
            // continues, just as for drivers without dynamic rate support.
            if enc.name == "h264_nvenc" && !changed {
                enc.codec.set_live_rate(target);
                enc.kbps = target;
                return Ok(None);
            }
            self.pending = Some(Pending::open(enc, frame, target)?);
        }
        let result = self.pending.as_mut().unwrap().poll(frame, cursor);
        if matches!(result, Ok(None)) {
            return Ok(None);
        }
        self.pending = None;
        self.applied = Instant::now();
        Ok(result?.map(|(next, idr)| {
            *enc = next;
            idr
        }))
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }
}

/// Prime a rate change without mutating the active codec or its prediction chain.
/// Switch only when the replacement on the same backend supplies an independent picture.
struct Pending {
    opening: mpsc::Receiver<Option<Encoder>>,
    priming: Option<ActiveEncoder>,
    name: &'static str,
    size: (i32, i32),
    profile: Profile,
    fps: u32,
    gpu: bool,
    // Keep the active codec's import failure visible across bitrate-only replacement.
    gpu_fallback: Option<(u8, i32)>,
    capture_adapter: Option<(u32, u32)>,
    pub kbps: u32,
    attempts: u8,
}

impl Pending {
    fn open(current: &ActiveEncoder, frame: &Frame, kbps: u32) -> Result<Self> {
        let name = current.name;
        let codec_name = *ENCODERS
            .iter()
            .find(|c| c.to_bytes() == name.as_bytes())
            .context("unknown active encoder")?;
        let size = current.size;
        let fps = current.fps;
        let texture = match &frame.pixels {
            Pixels::Texture(tex) if current.gpu_input => Some(tex.clone()),
            _ => None,
        };
        let (tx, opening) = mpsc::channel();
        thread::Builder::new()
            .name("H264 rate change".into())
            .spawn(move || {
                let gpu = texture.as_ref().map_or(ptr::null_mut(), |t| t.as_raw());
                let _ = tx.send(Encoder::new(codec_name, size, fps, kbps, gpu));
            })?;
        Ok(Self {
            opening,
            priming: None,
            name,
            size,
            profile: current.profile,
            fps,
            gpu: current.gpu_input,
            gpu_fallback: current.gpu_fallback,
            capture_adapter: current.capture_adapter,
            kbps,
            attempts: 0,
        })
    }

    pub fn poll(
        &mut self,
        frame: &Frame,
        cursor: Option<CursorShape>,
    ) -> Result<Option<(ActiveEncoder, Packet)>> {
        if self.priming.is_none() {
            let codec = match self.opening.try_recv() {
                Ok(result) => result.context("driver declined a second encoder")?,
                Err(mpsc::TryRecvError::Empty) => return Ok(None),
                Err(mpsc::TryRecvError::Disconnected) => bail!("encoder initialization stopped"),
            };
            self.priming = Some(ActiveEncoder {
                codec,
                name: self.name,
                size: self.size,
                profile: self.profile,
                fps: self.fps,
                kbps: self.kbps,
                gpu_input: self.gpu,
                gpu_fallback: self.gpu_fallback,
                capture_adapter: self.capture_adapter,
                cursors: Default::default(),
            });
        }
        self.attempts += 1;
        if let Some(packet) = self.priming.as_mut().unwrap().encode(frame, true, cursor)?
            && packet.1
        {
            return Ok(Some((self.priming.take().unwrap(), packet)));
        }
        ensure!(self.attempts < 12, "replacement did not produce a keyframe");
        Ok(None)
    }
}
