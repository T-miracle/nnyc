//! The media producer owns a single display and all native acquisition resources.
mod dxgi;
mod wgc;
pub(crate) use dxgi::adapter_vendor;
mod gdi;
use anyhow::{Context, Result};
use std::{sync::{mpsc, atomic::{AtomicBool, Ordering}}, thread, time::{Duration, Instant}};
use windows::Win32::{
    Foundation::E_ACCESSDENIED,
    Graphics::{Direct3D11::ID3D11Texture2D, Dxgi::*},
};

pub enum Pixels {
    Bgra(Vec<u8>),
    /// The synchronous encoder borrows the captured DIB until this frame is recycled.
    Dib(gdi::Bitmap),
    Texture(ID3D11Texture2D),
}
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels,
}

// A hung driver call cannot be cancelled by dropping its receiver. Bound it
// across display revisions; newer captures keep using GDI until it returns.
static OPENING_DUPLICATION: AtomicBool = AtomicBool::new(false);
struct OpeningPermit;
impl Drop for OpeningPermit {
    fn drop(&mut self) { OPENING_DUPLICATION.store(false, Ordering::Release); }
}
pub struct Desktop {
    monitor: u64,
    dxgi: Option<dxgi::Desktop>,
    wgc: Option<wgc::Desktop>,
    opening_wgc: Option<mpsc::Receiver<Result<wgc::Desktop>>>,
    wgc_tried: bool,
    // Device creation/recovery can block in a display driver after logon. Only
    // the result moves here; no acquisition runs concurrently on its context.
    opening: Option<mpsc::Receiver<Result<dxgi::Resources>>>,
    retry_at: Option<Instant>,
    retry_delay: Duration,
    last: Option<Frame>,
    pub backend: &'static str,
    /// Last acquisition failure, retained as a numeric HRESULT for host telemetry.
    pub last_error: Option<i32>,
}
impl Desktop {
    /// Startup may briefly use its preview while GPU resource creation finishes.
    pub fn opening_gpu(&self) -> bool {
        self.opening.is_some() || self.opening_wgc.is_some()
    }
    pub fn open(monitor: u64, force_gdi: bool) -> Self {
        let mut desktop = Self {
            monitor,
            dxgi: None,
            wgc: None,
            opening_wgc: None,
            wgc_tried: false,
            opening: None,
            retry_at: None,
            retry_delay: Duration::from_secs(1),
            last: None,
            backend: "gdi",
            last_error: None,
        };
        if !force_gdi {
            desktop.open_duplication();
        }
        desktop
    }
    fn open_duplication(&mut self) {
        let monitor = self.monitor;
        self.open_duplication_with(move || dxgi::Resources::open(monitor));
    }
    fn open_duplication_with(&mut self, open: impl FnOnce() -> Result<dxgi::Resources> + Send + 'static) {
        if OPENING_DUPLICATION.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            self.retry_at = Some(Instant::now() + Duration::from_millis(100));
            return;
        }
        let permit = OpeningPermit;
        self.retry_at = None;
        let (tx, rx) = mpsc::sync_channel(1);
        match thread::Builder::new().name("Desktop duplication open".into()).spawn(move || {
            let _permit = permit;
            let _ = tx.send(open());
        }) {
            Ok(_) => self.opening = Some(rx),
            Err(error) => self.duplication_failed(error.into()),
        }
    }
    fn poll_duplication(&mut self) {
        let Some(opening) = &self.opening else { return; };
        let result = match opening.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("DXGI initialization stopped")),
        };
        self.opening = None;
        match result {
            Ok(resources) => {
                self.dxgi = Some(dxgi::Desktop::new(resources, self.monitor, true));
                self.wgc = None;
                self.opening_wgc = None;
                self.wgc_tried = false;
            }
            Err(error) => self.duplication_failed(error),
        }
    }
    fn duplication_failed(&mut self, error: anyhow::Error) {
        self.dxgi = None;
        self.last_error = Some(error.downcast_ref::<windows::core::Error>().map_or(-1, |e| e.code().0));
        let transient = error
            .downcast_ref::<windows::core::Error>()
            .is_some_and(|e| {
                matches!(
                    e.code(),
                    DXGI_ERROR_ACCESS_LOST
                        | DXGI_ERROR_DEVICE_RESET
                        | DXGI_ERROR_DEVICE_REMOVED
                        | DXGI_ERROR_SESSION_DISCONNECTED
                        | DXGI_ERROR_MODE_CHANGE_IN_PROGRESS
                        | DXGI_ERROR_NOT_CURRENTLY_AVAILABLE
                        | E_ACCESSDENIED
                )
            });
        self.retry_at = transient.then(|| Instant::now() + self.retry_delay);
        self.retry_delay = (self.retry_delay * 2).min(Duration::from_secs(30));
        eprintln!("DXGI unavailable on selected display: {error}");
        if self.monitor != 0 && !self.wgc_tried {
            self.wgc_tried = true;
            let monitor = self.monitor;
            let (tx, rx) = mpsc::sync_channel(1);
            if thread::Builder::new().name("Windows Graphics Capture open".into()).spawn(move || {
                let _ = tx.send(wgc::Desktop::open(monitor));
            }).is_ok() { self.opening_wgc = Some(rx); }
        }
    }
    pub fn frame(&mut self, cursor_feedback: bool) -> Result<&Frame> {
        self.poll_duplication();
        if self.retry_at.is_some_and(|at| Instant::now() >= at) {
            self.open_duplication();
        }
        if let Some(opening) = &self.opening_wgc {
            match opening.try_recv() {
                Ok(result) => {
                    self.opening_wgc = None;
                    match result {
                        Ok(capture) => self.wgc = Some(capture),
                        Err(error) => eprintln!("Windows Graphics Capture unavailable: {error}"),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.opening_wgc = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(capture) = &mut self.wgc {
            match capture.next() {
                Ok(Some(frame)) => { self.last = Some(frame); self.backend = "wgc"; }
                Ok(None) => {}
                Err(error) => { self.wgc = None; eprintln!("Windows Graphics Capture stopped: {error}"); }
            }
            if self.wgc.is_some() && self.backend == "wgc" {
                return self.last.as_ref().context("No WGC pixels");
            }
        }
        let next = self.dxgi.as_mut().map(|duplication| duplication.next());
        self.update(next, cursor_feedback)
    }
    fn update(
        &mut self,
        next: Option<Result<dxgi::Acquisition>>,
        cursor_feedback: bool,
    ) -> Result<&Frame> {
        let monitor = self.monitor;
        self.update_with(next, |last| {
            let rect = gdi::monitor_rect(monitor)?;
            gdi::Bitmap::reuse(rect, last)?.capture(cursor_feedback)
        })
    }
    fn update_with(
        &mut self,
        next: Option<Result<dxgi::Acquisition>>,
        gdi: impl FnOnce(Option<Frame>) -> Result<Frame>,
    ) -> Result<&Frame> {
        match next {
            Some(Ok(dxgi::Acquisition::Image(frame))) => {
                self.last = Some(frame);
                self.backend = "dxgi";
                self.retry_delay = Duration::from_secs(1);
            }
            Some(Ok(dxgi::Acquisition::Unchanged)) if self.backend == "dxgi" => {}
            other => {
                if let Some(Err(e)) = other {
                    self.duplication_failed(e);
                }
                self.last = Some(gdi(self.last.take())?);
                self.backend = "gdi";
            }
        }
        self.last.as_ref().context("No desktop pixels")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires an unlocked Windows 10/11 display with Graphics Capture"]
    fn unsupported_duplication_recovers_gpu_capture() -> Result<()> {
        crate::overlay::init_dpi();
        let monitor = crate::overlay::selected_monitor(-1, 0)?;
        // Reopen and close in the same process as display/session transitions do.
        for _ in 0..4 {
            let mut capture = Desktop::open(monitor, true);
            capture.open_duplication_with(|| Err(windows::core::Error::from_hresult(DXGI_ERROR_UNSUPPORTED).into()));
            let until = Instant::now() + Duration::from_secs(3);
            let mut recovered = false;
            while Instant::now() < until {
                let gpu = matches!(capture.frame(false)?.pixels, Pixels::Texture(_));
                if capture.backend == "wgc" && gpu { recovered = true; break; }
                thread::sleep(Duration::from_millis(10));
            }
            anyhow::ensure!(recovered, "unsupported DXGI left the desktop on {} instead of GPU capture", capture.backend);
        }
        Ok(())
    }
    #[test]
    fn rebuilding_duplication_does_not_stop_fallback_frames() -> Result<()> {
        let mut capture = Desktop::open(0, true);
        let begin = Instant::now();
        capture.open_duplication_with(|| {
            std::thread::sleep(Duration::from_millis(180));
            Err(windows::core::Error::from_hresult(DXGI_ERROR_ACCESS_LOST).into())
        });
        let frame = capture.update_with(None, |_| Ok(Frame {
            width: 1, height: 1, pixels: Pixels::Bgra(vec![128; 4]),
        }))?;
        assert_eq!(frame.width, 1);
        assert!(begin.elapsed() < Duration::from_millis(100), "driver rebuild stalled ordinary frames for {:?}", begin.elapsed());
        Ok(())
    }
    #[test]
    fn cursor_startup_refreshes_gdi_until_the_first_dxgi_image() -> Result<()> {
        use dxgi::Acquisition::{Image, PointerNeedsGdi, Unchanged};
        let mut capture = Desktop::open(0, true);
        let image = |value| Frame {
            width: 1,
            height: 1,
            pixels: Pixels::Bgra(vec![value; 4]),
        };
        let mut counter = 0;
        let mut fresh_gdi = |_| {
            counter += 1;
            Ok(image(counter))
        };
        for event in [PointerNeedsGdi, Unchanged, PointerNeedsGdi] {
            capture.update_with(Some(Ok(event)), &mut fresh_gdi)?;
            assert_eq!(capture.backend, "gdi");
            assert!(capture.retry_at.is_none());
        }
        assert_eq!(counter, 3);
        for event in [Image(image(90)), Unchanged] {
            let frame =
                capture.update_with(Some(Ok(event)), |_| panic!("unexpected GDI capture"))?;
            assert!(matches!(&frame.pixels, Pixels::Bgra(bytes) if bytes[0]==90));
            assert_eq!(capture.backend, "dxgi");
        }
        Ok(())
    }
    #[test]
    fn duplication_retry_only_runs_for_recoverable_failures_and_backs_off() {
        let mut capture = Desktop::open(0, true);
        assert!(capture.retry_at.is_none());
        for seconds in [1, 2, 4, 8, 16, 30, 30] {
            let now = Instant::now();
            let lost = windows::core::Error::from_hresult(DXGI_ERROR_ACCESS_LOST);
            capture.duplication_failed(lost.into());
            let deadline = capture.retry_at.unwrap();
            assert!(deadline >= now + Duration::from_secs(seconds));
            assert!(deadline <= Instant::now() + Duration::from_secs(seconds));
        }
        let unsupported = windows::core::Error::from_hresult(DXGI_ERROR_UNSUPPORTED);
        capture.duplication_failed(unsupported.into());
        assert!(capture.retry_at.is_none());
    }

    #[test]
    #[ignore = "requires an unlocked display supplying BGRA to Desktop Duplication"]
    fn retains_selected_display_on_access_loss() -> Result<()> {
        crate::overlay::init_dpi();
        let device = std::env::var("DESK_TEST_CAPTURE_DEVICE").ok();
        let handle = crate::overlay::selected_monitor(
            -1,
            crate::overlay::monitor_handle(device.as_deref())?,
        )?;
        let mut capture = Desktop::open(handle, false);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while capture.backend != "dxgi" && std::time::Instant::now() < until {
            capture.frame(false)?;
        }
        anyhow::ensure!(capture.backend == "dxgi", "DXGI first frame missing");
        let before = capture.last.as_ref().map(|f| (f.width, f.height));
        let e = windows::core::Error::from_hresult(
            windows::Win32::Graphics::Dxgi::DXGI_ERROR_ACCESS_LOST,
        );
        capture.update(Some(Err(e.into())), false)?;
        anyhow::ensure!(capture.backend == "gdi" && capture.dxgi.is_none());
        let next = capture.frame(false)?;
        anyhow::ensure!(
            before == Some((next.width, next.height)) && matches!(next.pixels, Pixels::Dib(_))
        );
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while capture.backend != "dxgi" && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(12));
            capture.frame(false)?;
        }
        anyhow::ensure!(
            capture.backend == "dxgi",
            "DXGI did not recover on the selected display"
        );
        anyhow::ensure!(capture.last.as_ref().map(|f| (f.width, f.height)) == before);
        Ok(())
    }
}
