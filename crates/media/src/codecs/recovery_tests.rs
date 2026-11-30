use super::*;
use anyhow::Context;

const W: usize = 256;
const H: usize = 128;

#[test]
#[ignore = "requires a Windows D3D11 adapter; uses a hidden synthetic video window"]
fn resizing_viewer_keeps_the_decoder_and_next_video_frame() -> Result<()> {
    use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
    struct Window(HWND);
    impl Drop for Window { fn drop(&mut self) { unsafe { DestroyWindow(self.0); } } }
    let window = Window(unsafe { CreateWindowExW(0, windows_sys::w!("STATIC"),
        windows_sys::w!("DeskStream resize regression"), WS_POPUP, 0, 0, 800, 450,
        ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null()) });
    ensure!(!window.0.is_null(), "fixture window");
    let (mut decoder, backend) = Decoder::probe(false, window.0 as usize)?;
    ensure!(backend == "d3d11va_h264", "hardware decoder required");
    decoder.refresh_surface()?;
    assert_eq!(decoder.viewport(), (0, 0), "resize must not display the codec probe before the first remote picture");
    let mut encoder = Encoder::new(c"libopenh264", (W as i32, H as i32), 30, 2000, ptr::null_mut()).context("fixture encoder")?;
    for (n, (w, h)) in [(800, 450), (640, 640), (1200, 400), (400, 900), (801, 451), (800, 450)].into_iter().enumerate() {
        unsafe { SetWindowPos(window.0, ptr::null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE); }
        let (data, key) = encoder.encode(&desktop(n), n == 0)?.context("frame")?;
        assert_eq!(key, n == 0, "resizing must not need a new keyframe");
        ensure!(decoder.decode(&data)?.is_some(), "next frame disappeared at {w}x{h}");
        ensure!(decoder.present()?, "next frame not presented at {w}x{h}");
    }
    Ok(())
}

#[test]
#[ignore = "requires D3D11 video processing; checks real rendered pixels from a synthetic image"]
fn wide_and_tall_viewports_preserve_the_video_aspect_ratio() -> Result<()> {
    let frame = Frame { width: 320, height: 180, pixels: Pixels::Bgra(vec![220; 320 * 180 * 4]) };
    let mut encoder = Encoder::new(c"libopenh264", (320, 180), 30, 2000, ptr::null_mut()).context("fixture encoder")?;
    let packet = encoder.encode(&frame, true)?.context("fixture frame")?.0;
    for software in [false, true] {
        let (mut decoder, backend) = Decoder::probe(software, 0)?;
        ensure!(decoder.decode(&packet)?.is_some());
        for (w, h) in [(640, 640), (1200, 400), (400, 900), (801, 451)] {
            let ratio = (w as f64 / 320.0).min(h as f64 / 180.0);
            let (vw, vh) = ((320.0 * ratio) as i32, (180.0 * ratio) as i32);
            let (left, top) = ((w - vw) / 2, (h - vh) / 2);
            for y in [0, h / 2, h - 1] {
                let mut row = vec![0u8; w as usize * 4];
                ensure!(unsafe { desk_test_render_row(decoder.raw.as_ptr(), w, h, y, row.as_mut_ptr(), row.len() as i32) } == 0);
                for x in [0, left + vw / 2, w - 1] {
                    let inside = x >= left && x < left + vw && y >= top && y < top + vh;
                    let level = row[x as usize * 4];
                    ensure!(if inside { level > 180 } else { level < 8 },
                        "{backend} stretched {w}x{h} at ({x},{y}), level {level}, expected inside={inside}");
                }
            }
        }
    }
    Ok(())
}

// A new tile appears once and stays put while a second tile keeps moving.
// Losing that one reference can leave a stale tile on otherwise changing frames.
fn desktop(n: usize) -> Frame {
    let mut pixels = vec![255; W * H * 4];
    for (i, pixel) in pixels.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i % W, i / W);
        let level = if n >= 4 && (32..96).contains(&x) && (16..80).contains(&y) {
            228 - ((x / 8 + y / 8) % 2) as u8 * 48
        } else if (88..104).contains(&y) && (x + W - 8 * n) % W < 32 {
            175
        } else {
            32
        };
        pixel[..3].fill(level);
    }
    Frame {
        width: W as u32,
        height: H as u32,
        pixels: Pixels::Bgra(pixels),
    }
}

#[test]
fn dropped_reference_never_presents_stale_blocks() -> Result<()> {
    check_dropped_reference(true)
}

#[test]
#[ignore = "requires a D3D11 video decoding adapter"]
fn d3d11_recovers_dropped_reference_without_software_fallback() -> Result<()> {
    check_dropped_reference(false)
}

fn check_dropped_reference(software: bool) -> Result<()> {
    let mut encoder = Encoder::new(
        c"libopenh264",
        (W as i32, H as i32),
        30,
        2000,
        ptr::null_mut(),
    )
    .context("fixture encoder")?;
    let (mut reference, _) = Decoder::probe(software, 0)?;
    let (mut viewer, backend) = Decoder::probe(software, 0)?;
    assert_eq!(
        backend,
        if software {
            "ffmpeg_h264"
        } else {
            "d3d11va_h264"
        }
    );
    let mut damaged = Vec::new();
    let mut received = Vec::new();
    for n in 0..16 {
        let (unit, key) = encoder
            .encode(&desktop(n), n == 0 || n == 12)?
            .context("encoded frame")?;
        ensure!(key == (n == 0 || n == 12), "unexpected frame type at {n}");
        ensure!(reference.decode(&unit)?.is_some());
        if n == 4 {
            continue;
        }
        let result = viewer.decode(&unit);
        if let Err(e) = &result {
            assert!(e.is::<DamagedPicture>(), "{e}");
        }
        if let Ok(Some((_, _, hardware))) = result {
            assert_eq!(hardware, !software);
            assert!(viewer.verified_picture());
            let (truth, ts) = reference.luma(W, H).context("reference luma")?;
            let (shown, ss) = viewer.luma(W, H).context("viewer luma")?;
            let different = (0..H)
                .map(|y| {
                    truth[y * ts..y * ts + W]
                        .iter()
                        .zip(&shown[y * ss..y * ss + W])
                        .filter(|(a, b)| a.abs_diff(**b) > 16)
                        .count()
                })
                .sum::<usize>();
            if different > 0 {
                damaged.push((n, different));
            }
            received.push(n);
        }
    }
    assert!(
        received.starts_with(&[0, 1, 2, 3]) && received.ends_with(&[12, 13, 14, 15]),
        "{received:?}"
    );
    assert!(
        damaged.is_empty(),
        "displayed damaged frames and wrong luma pixels: {damaged:?}"
    );
    assert_eq!(received, [0, 1, 2, 3, 12, 13, 14, 15]);
    Ok(())
}

#[test]
fn damaged_idr_cannot_end_recovery_and_unchanged_desktop_can_repair_it() -> Result<()> {
    let mut encoder = Encoder::new(
        c"libopenh264",
        (W as i32, H as i32),
        30,
        2000,
        ptr::null_mut(),
    )
    .context("fixture encoder")?;
    let (mut viewer, _) = Decoder::probe(true, 0)?;
    let (mut reference, _) = Decoder::probe(true, 0)?;
    let still = desktop(6);
    for n in 0..7 {
        let (mut unit, key) = encoder
            .encode(&still, matches!(n, 0 | 3 | 5))?
            .context("encoded frame")?;
        assert_eq!(key, matches!(n, 0 | 3 | 5));
        ensure!(reference.decode(&unit)?.is_some());
        if n == 1 || n == 3 {
            unit.truncate(unit.len() - 2);
        }
        let actual = viewer.decode(&unit);
        if (1..5).contains(&n) {
            assert!(actual.unwrap_err().is::<DamagedPicture>());
        } else {
            ensure!(actual?.is_some());
            assert_eq!(viewer.decoded_key, key);
            let (clean, cs) = reference.luma(W, H).context("reference luma")?;
            let (shown, ss) = viewer.luma(W, H).context("viewer luma")?;
            assert!((0..H).all(|y| clean[y * cs..y * cs + W] == shown[y * ss..y * ss + W]));
        }
    }
    Ok(())
}
