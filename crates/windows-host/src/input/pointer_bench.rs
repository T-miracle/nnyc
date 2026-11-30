//! Opt-in Windows diagnostic. Exercises live coordinate lookup only, without moving the cursor.
use super::{absolute_axis, absolute_point};
use crate::monitors;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::time::Instant;
use windows_sys::Win32::UI::HiDpi::GetThreadDpiAwarenessContext;

/// The previous input handler asked the full display-settings enumerator for every point.
fn before(id: &str, x: f64, y: f64) -> Result<(i32, i32)> {
    let all = monitors()?;
    let m = all
        .iter()
        .find(|m| m.id == id)
        .context("display detached")?;
    let bounds = all
        .iter()
        .fold([i64::MAX, i64::MAX, i64::MIN, i64::MIN], |b, m| {
            let (x, y) = (i64::from(m.x), i64::from(m.y));
            [
                b[0].min(x),
                b[1].min(y),
                b[2].max(x + i64::from(m.width)),
                b[3].max(y + i64::from(m.height)),
            ]
        });
    Ok((
        absolute_axis(x, m.x, m.width, bounds[0], bounds[2])?,
        absolute_axis(y, m.y, m.height, bounds[1], bounds[3])?,
    ))
}

fn distribution(mut samples: Vec<f64>) -> Value {
    samples.sort_by(f64::total_cmp);
    json!({"samples":samples.len(), "median_ms":samples[samples.len() / 2],
        "p95_ms":samples[(samples.len() * 95).div_ceil(100) - 1]})
}

#[test]
#[ignore = "read-only benchmark against this Windows machine's active display layout"]
fn measure_real_pointer_lookup() -> Result<()> {
    let active = monitors()?;
    let primary = active
        .iter()
        .find(|m| m.primary)
        .context("no primary monitor")?;
    let original_dpi = unsafe { GetThreadDpiAwarenessContext() };
    for monitor in &active {
        for (x, y) in [(0., 0.), (1., 1.), (0.501, 0.499), (0.25, 0.75)] {
            assert_eq!(
                absolute_point(&monitor.id, x, y)?,
                before(&monitor.id, x, y)?
            );
        }
    }
    assert!(absolute_point("DeskStream-missing-display", 0.5, 0.5).is_err());
    assert_eq!(original_dpi, unsafe { GetThreadDpiAwarenessContext() });

    let mut prior = Vec::new();
    let mut revised = Vec::new();
    for i in 0..1_000 {
        let x = f64::from(i % 137) / 136.;
        let y = f64::from(i % 181) / 180.;
        // Interleave order and compare exactly the same display and coordinates.
        let mut sample = |new| -> Result<(i32, i32)> {
            let start = Instant::now();
            let point = if new {
                absolute_point(&primary.id, x, y)
            } else {
                before(&primary.id, x, y)
            }?;
            let ms = start.elapsed().as_secs_f64() * 1000.;
            if new {
                revised.push(ms)
            } else {
                prior.push(ms)
            }
            Ok(point)
        };
        assert_eq!(sample(i % 2 == 0)?, sample(i % 2 != 0)?);
    }
    println!(
        "{}",
        json!({"endpoint":"host pointer coordinate conversion before SendInput",
        "active_monitors":active.len(), "primary_pixels":[primary.width, primary.height],
        "before":distribution(prior), "after":distribution(revised)})
    );
    Ok(())
}
