//! Show the selected desktop while its hardware pipeline starts. Each display
//! revision hands the same track from its temporary IDRs to its regular encoder.
use super::*;

pub(super) struct Publisher<F> {
    send: F,
    primary_revision: Option<u64>,
}
impl<F: FnMut(Packet, u32, u32) -> Result<()>> Publisher<F> {
    pub fn new(send: F) -> Self {
        Self {
            send,
            primary_revision: None,
        }
    }
    pub fn primary(&mut self, revision: u64, packet: Packet, size: (i32, i32)) -> Result<()> {
        self.primary_revision = Some(revision);
        (self.send)(packet, size.0 as u32, size.1 as u32)
    }
}

pub(super) struct StartupVideo {
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}
impl StartupVideo {
    pub fn spawn<F>(
        settings: Arc<Mutex<Settings>>,
        output: Arc<Mutex<Publisher<F>>>,
    ) -> Result<Self>
    where
        F: FnMut(Packet, u32, u32) -> Result<()> + Send + 'static,
    {
        let (stop, rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("Desktop startup picture".into())
            .spawn(move || {
                loop {
                    let cfg = *settings.lock().unwrap();
                    if let Err(e) = Self::send_until_ready(&rx, &settings, &output, cfg) {
                        eprintln!("Startup picture unavailable: {e}");
                    }
                    while settings.lock().unwrap().revision == cfg.revision {
                        if rx.recv().is_err() { return; }
                    }
                }
            })?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }

    pub fn display_changed(&self) {
        if let Some(wake) = &self.stop { let _ = wake.send(()); }
    }

    fn send_until_ready<F>(
        stop: &mpsc::Receiver<()>,
        settings: &Mutex<Settings>,
        output: &Mutex<Publisher<F>>,
        selected: Settings,
    ) -> Result<()>
    where
        F: FnMut(Packet, u32, u32) -> Result<()>,
    {
        // A quick hardware start incurs no second capture or encoder.
        let mut delay = if selected.epoch.is_some() { Duration::ZERO } else { Duration::from_millis(160) };
        let mut desktop = None;
        let mut encoder: Option<ActiveEncoder> = None;
        loop {
            match stop.recv_timeout(delay) {
                Ok(()) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            let mut config = *settings.lock().unwrap();
            if config.revision != selected.revision || output.lock().unwrap().primary_revision == Some(selected.revision) {
                break;
            }
            config.limits.max_fps = Some(config.limits.max_fps.unwrap_or(12).min(12));
            config.network = Some(config.network.unwrap_or(1500).min(1500));
            let frame = desktop
                .get_or_insert_with(|| Desktop::open(config.monitor, true))
                .frame(false)?;
            let (fps, cap) = config.effective_limits(true);
            let target = config.network.unwrap().min(cap);
            let size = fit(Profile::Low, frame.width, frame.height);
            let (packet, size) = match &mut encoder {
                Some(enc) if enc.size == size && enc.kbps == target && enc.fps == fps => {
                    (enc.encode(frame, true, None)?, enc.size)
                }
                _ => {
                    let (enc, idr) = select_encoder(frame, config, true, None)?;
                    let size = enc.size;
                    encoder = Some(enc);
                    (Some(idr), size)
                }
            };
            if let Some(mut idr) = packet.filter(|p| p.1) {
                if let Some(epoch) = config.epoch { crate::cursor_feedback::mark_display(&mut idr.0, epoch); }
                let current = settings.lock().unwrap();
                let mut publisher = output.lock().unwrap();
                if current.revision != selected.revision || publisher.primary_revision == Some(selected.revision) {
                    break;
                }
                (publisher.send)(idr, size.0 as u32, size.1 as u32)?;
            }
            delay = Duration::from_secs(1) / fps;
        }
        Ok(())
    }
}
impl Drop for StartupVideo {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an unlocked Windows desktop"]
    fn startup_picture_decodes_and_stops_at_primary_handoff() -> Result<()> {
        let settings = Arc::new(Mutex::new(Settings {
            profile: Profile::Balanced,
            limits: VideoLimits::default(),
            network: None,
            display_max_fps: 60,
            relay: false,
            monitor: overlay::selected_monitor(-1, 0)?,
            revision: 0,
            epoch: None,
            cursor_feedback: CursorFeedback::default(),
        }));
        let (tx, rx) = mpsc::channel();
        let output = Arc::new(Mutex::new(Publisher::new(move |p, w, h| {
            tx.send((p, w, h))?;
            Ok(())
        })));
        let start = Instant::now();
        let producer = StartupVideo::spawn(settings, output.clone())?;
        let ((data, key), width, height) = rx.recv_timeout(Duration::from_secs(6))?;
        let first = start.elapsed();
        let (mut decoder, _) = crate::codecs::Decoder::probe(true, 0)?;
        assert!(key && width <= 1280 && height <= 720);
        assert_eq!(
            decoder.decode(&data)?,
            Some((width as i32, height as i32, false))
        );
        let _next = rx.recv_timeout(Duration::from_secs(3))?;
        {
            let mut publisher = output.lock().unwrap();
            // The sentinel uses the same handoff as a regular hardware IDR.
            publisher.primary(0, (vec![], true), (width as i32, height as i32))?;
        }
        while !rx.recv_timeout(Duration::from_secs(1))?.0.0.is_empty() {}
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        drop(producer);
        eprintln!(
            "First decodable real startup picture in {} ms ({}x{}); primary handoff retired its producer",
            first.as_millis(),
            width,
            height
        );
        Ok(())
    }
}
