//! Bounded, in-memory console frames. Capture/encoding and local RPC never block the UI engine.
use anyhow::{Context, Result, ensure};
use desk_windows::console::{Client, Frame, Input};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

pub(crate) struct Host {
    input: mpsc::SyncSender<(Uuid, Input)>,
    frames: mpsc::Receiver<Result<Frame>>,
    stop: Arc<AtomicBool>,
    capture_ready: Arc<AtomicBool>,
    serial: u64,
    sent: Option<(u64, Uuid, Instant)>,
    presented: Option<Uuid>,
    pending: Option<Frame>,
}

impl Host {
    pub fn start(device: String) -> Result<Self> {
        let (input, commands) = mpsc::sync_channel(32);
        let (frames, received) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let capture_ready = Arc::new(AtomicBool::new(true));
        let ready = capture_ready.clone();
        std::thread::Builder::new()
            .name("Windows console".into())
            .spawn(move || {
                let result = pump(&device, &commands, &frames, &stopped, &ready);
                if let Err(error) = result {
                    let _ = frames.try_send(Err(error));
                }
            })?;
        Ok(Self {
            input,
            frames: received,
            stop,
            capture_ready,
            serial: 0,
            sent: None,
            presented: None,
            pending: None,
        })
    }

    /// Await a real paint receipt before allowing input or another full frame to enter SCTP.
    pub fn next(&mut self) -> Result<Option<(u64, Frame)>> {
        match self.frames.try_recv() {
            Ok(frame) => self.pending = Some(frame?),
            Err(mpsc::TryRecvError::Disconnected) => {
                anyhow::bail!("Windows 登录组件已停止，正在重新连接")
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        ensure!(
            self.sent
                .is_none_or(|(_, _, at)| at.elapsed() < Duration::from_secs(5)),
            "主控登录页显示超时"
        );
        if self.sent.is_some() {
            return Ok(None);
        }
        let Some(frame) = self.pending.take() else {
            return Ok(None);
        };
        self.serial = self.serial.checked_add(1).context("登录画面序号溢出")?;
        if self.presented != Some(frame.geometry.id) {
            self.presented = None;
        }
        self.sent = Some((self.serial, frame.geometry.id, Instant::now()));
        Ok(Some((self.serial, frame)))
    }

    pub fn presented(&mut self, serial: u64, expected_layout: Uuid) -> Result<()> {
        let (sent, layout, _) = self.sent.context("没有等待显示的登录画面")?;
        ensure!(
            sent == serial && layout == expected_layout,
            "登录画面显示回执已过期"
        );
        self.presented = Some(layout);
        self.sent = None;
        self.capture_ready.store(true, Ordering::Release);
        Ok(())
    }

    pub fn input(&self, layout: Uuid, input: Input) -> Result<()> {
        ensure!(
            self.presented == Some(layout),
            "请等待当前登录画面显示后再操作"
        );
        self.input
            .try_send((layout, input))
            .map_err(|_| anyhow::anyhow!("登录屏输入队列繁忙"))
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn pump(
    device: &str,
    input: &mpsc::Receiver<(Uuid, Input)>,
    output: &mpsc::SyncSender<Result<Frame>>,
    stop: &AtomicBool,
    capture_ready: &AtomicBool,
) -> Result<()> {
    let mut client = Client::connect()?;
    let mut next_frame = Instant::now();
    let mut pending = None;
    let mut incremental = false;
    while !stop.load(Ordering::Acquire) {
        let wait = if capture_ready.load(Ordering::Acquire) {
            next_frame.saturating_duration_since(Instant::now())
        } else { Duration::from_millis(8) };
        match input.recv_timeout(wait) {
            Ok((layout, event)) => {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                client.input(layout, event)?;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if Instant::now() >= next_frame && capture_ready.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
            if let Some(frame) = client.frame(device, incremental)? {
                // No dependent patch may advance until the viewer paints this baseline.
                capture_ready.store(false, Ordering::Release);
                incremental = true;
                pending = Some(Ok(frame));
            }
            next_frame = Instant::now() + Duration::from_millis(16);
        }
        // Keep the one unacknowledged baseline until the UI engine accepts it.
        // Dropping it would invalidate the next incremental patch.
        if let Some(frame) = pending.take() {
            match output.try_send(frame) {
                Err(mpsc::TrySendError::Full(frame)) => pending = Some(frame),
                Err(mpsc::TrySendError::Disconnected(_)) => break,
                Ok(()) => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use desk_windows::console::Geometry;

    #[test]
    fn login_input_requires_the_presented_layout_and_frames_stay_bounded() -> Result<()> {
        let (input, received_input) = mpsc::sync_channel(32);
        let (frames, received_frames) = mpsc::sync_channel(1);
        let stopped = Arc::new(AtomicBool::new(false));
        let mut host = Host {
            input,
            frames: received_frames,
            stop: stopped.clone(),
            capture_ready: Arc::new(AtomicBool::new(false)),
            serial: 0,
            sent: None,
            presented: None,
            pending: None,
        };
        let first = Uuid::new_v4();
        let next = Uuid::new_v4();
        let frame = |id| Frame {
            geometry: Geometry {
                id,
                canvas: [1920, 1080],
                monitor: [0, 0, 1920, 1080],
            },
            jpeg: Some(String::new()),
            patch: None,
        };
        frames.send(Ok(frame(first)))?;
        assert_eq!(host.next()?.unwrap().0, 1);
        assert!(host.input(first, Input::Key { symbol: 0xff0d }).is_err());
        assert!(
            host.presented(1, next).is_err(),
            "a receipt for another layout must not authorize input"
        );
        frames.send(Ok(frame(next)))?;
        assert!(
            host.next()?.is_none(),
            "only one full frame may be in flight"
        );
        host.presented(1, first)?;
        host.input(first, Input::Key { symbol: 0xff0d })?;
        assert_eq!(received_input.try_recv()?.0, first);
        assert_eq!(host.next()?.unwrap().0, 2);
        assert!(host.input(first, Input::Click { x: 0, y: 0 }).is_err());
        assert!(host.input(next, Input::Click { x: 0, y: 0 }).is_err());
        host.presented(2, next)?;
        host.input(next, Input::Click { x: 0, y: 0 })?;
        drop(host);
        assert!(
            stopped.load(Ordering::Acquire),
            "disconnect must revoke the capture worker"
        );
        Ok(())
    }
}
