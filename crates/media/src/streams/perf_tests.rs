//! Hardware diagnostics exercise the same capture and codec boundary as a session.
use super::*;

#[test]
#[ignore = "measures real desktop capture and hardware encoding without saving pixels"]
fn desktop_capture_and_encode_budget() -> Result<()> {
    overlay::init_dpi();
    let monitor = overlay::selected_monitor(-1, 0)?;
    let settings = Settings { profile: Profile::Balanced, limits: VideoLimits::default(), network: None,
        display_max_fps: 60, relay: false, monitor, revision: 0, epoch: None, cursor_feedback: Default::default() };
    for gdi in [true, false] {
        let mut desktop = Desktop::open(monitor, gdi);
        if !gdi {
            for _ in 0..100 { desktop.frame(false)?; if desktop.backend == "dxgi" { break; } }
        }
        let (mut encoder, _) = select_encoder(desktop.frame(false)?, settings, false, None)?;
        let (mut capture_ms, mut encode_ms) = (Mean::default(), Mean::default());
        let start = Instant::now();
        let mut frames = 0;
        for n in 0..180 {
            let begin = Instant::now();
            let frame = desktop.frame(false)?;
            capture_ms.add(begin.elapsed());
            let begin = Instant::now();
            frames += usize::from(encoder.encode(frame, n % 60 == 0, None)?.is_some());
            encode_ms.add(begin.elapsed());
        }
        eprintln!("CAPTURE_BUDGET source={} encoder={} capture_ms={:.3} encode_ms={:.3} throughput_fps={:.2} frames={frames}",
            desktop.backend, encoder.name, capture_ms.peek().unwrap(), encode_ms.peek().unwrap(), frames as f64/start.elapsed().as_secs_f64());
    }
    Ok(())
}
