use super::{Frame, Pixels};
use crate::cursor_feedback::CursorShape;
use anyhow::{Context, Result, ensure};
use std::{mem::size_of, ptr};
use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::*, UI::WindowsAndMessaging::*};

pub(super) fn monitor_rect(monitor: u64) -> Result<RECT> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    ensure!(
        unsafe { GetMonitorInfoW(monitor as HMONITOR, &mut info) } != 0,
        "Selected monitor disconnected"
    );
    Ok(info.rcMonitor)
}

fn blit(target: HDC, source: HDC, r: RECT) -> Result<()> {
    ensure!(
        unsafe {
            BitBlt(
                target,
                0,
                0,
                r.right - r.left,
                r.bottom - r.top,
                source,
                r.left,
                r.top,
                SRCCOPY | CAPTUREBLT,
            )
        } != 0,
        "BitBlt failed: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

/// Refresh an existing GDI-compatible GPU surface, including the current cursor.
pub(super) fn capture_to(target: HDC, rect: RECT) -> Result<()> {
    let source = unsafe { GetDC(ptr::null_mut()) };
    ensure!(!source.is_null(), "Cannot open desktop DC");
    let result = blit(target, source, rect);
    unsafe { ReleaseDC(ptr::null_mut(), source) };
    result?;
    cursor(target, rect);
    unsafe { GdiFlush() };
    Ok(())
}

fn cursor_snapshot() -> Option<CURSORINFO> {
    let mut cur = CURSORINFO {
        cbSize: size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    (unsafe { GetCursorInfo(&mut cur) } != 0).then_some(cur)
}

pub(super) fn cursor(dc: HDC, rect: RECT) {
    if let Some(cur) = cursor_snapshot() {
        paint_cursor(dc, rect, cur, false);
    }
}

// Match shared Windows cursors by identity; application-defined HCURSORs keep their original pixels.
fn standard_shape(handle: HCURSOR) -> Option<CursorShape> {
    use CursorShape::*;
    static SHAPES: std::sync::OnceLock<[(usize, CursorShape); 14]> = std::sync::OnceLock::new();
    let shapes = SHAPES.get_or_init(|| {
        [
            (IDC_ARROW, Arrow),
            (IDC_IBEAM, IBeam),
            (IDC_WAIT, Wait),
            (IDC_CROSS, Cross),
            (IDC_UPARROW, UpArrow),
            (IDC_SIZENWSE, SizeNwSe),
            (IDC_SIZENESW, SizeNeSw),
            (IDC_SIZEWE, SizeWe),
            (IDC_SIZENS, SizeNs),
            (IDC_SIZEALL, SizeAll),
            (IDC_NO, No),
            (IDC_HAND, Hand),
            (IDC_APPSTARTING, AppStarting),
            (IDC_HELP, Help),
        ]
        .map(|(id, shape)| (unsafe { LoadCursorW(ptr::null_mut(), id) } as usize, shape))
    });
    shapes
        .iter()
        .find(|(h, _)| *h == handle as usize)
        .map(|(_, shape)| *shape)
}

fn paint_cursor(dc: HDC, rect: RECT, cur: CURSORINFO, feedback: bool) -> Option<CursorShape> {
    unsafe {
        if cur.flags != CURSOR_SHOWING || cur.hCursor.is_null() {
            return None;
        }
        if feedback
            && (rect.left..rect.right).contains(&cur.ptScreenPos.x)
            && (rect.top..rect.bottom).contains(&cur.ptScreenPos.y)
            && let Some(shape) = standard_shape(cur.hCursor)
        {
            return Some(shape);
        }
        // GetIconInfo allocates copies of the mask and color bitmaps; the cursor handle is borrowed.
        let mut icon = ICONINFO::default();
        if GetIconInfo(cur.hCursor, &mut icon) == 0 {
            return None;
        }
        DrawIconEx(
            dc,
            cur.ptScreenPos.x - rect.left - icon.xHotspot as i32,
            cur.ptScreenPos.y - rect.top - icon.yHotspot as i32,
            cur.hCursor,
            0,
            0,
            0,
            ptr::null_mut(),
            DI_NORMAL,
        );
        if !icon.hbmColor.is_null() {
            DeleteObject(icon.hbmColor);
        }
        if !icon.hbmMask.is_null() {
            DeleteObject(icon.hbmMask);
        }
    }
    None
}

/// A top-down DIB, its selected DC, and the original selected object all stay on the capture thread.
pub(crate) struct Bitmap {
    rect: RECT,
    screen: HDC,
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    data: *mut u8,
    len: usize,
    pub(crate) separate_cursor: Option<CursorShape>,
}
impl Bitmap {
    /// Reclaim the previous frame's DC and selected DIB after its last encoder borrow.
    pub(super) fn reuse(rect: RECT, previous: Option<Frame>) -> Result<Self> {
        if let Some(Frame {
            pixels: Pixels::Dib(bitmap),
            ..
        }) = previous
            && bitmap.fits(rect)
        {
            return Ok(bitmap);
        }
        Self::new(rect)
    }
    pub fn new(rect: RECT) -> Result<Self> {
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        ensure!(w > 0 && h > 0, "Display has no visible pixels");
        let len = (w as usize)
            .checked_mul(h as usize)
            .and_then(|s| s.checked_mul(4))
            .context("Invalid monitor size")?;
        let mut surface = Self {
            rect,
            screen: ptr::null_mut(),
            dc: ptr::null_mut(),
            bitmap: ptr::null_mut(),
            previous: ptr::null_mut(),
            data: ptr::null_mut(),
            len,
            separate_cursor: None,
        };
        unsafe {
            surface.screen = GetDC(ptr::null_mut());
            ensure!(!surface.screen.is_null(), "Cannot open desktop DC");
            surface.dc = CreateCompatibleDC(surface.screen);
            ensure!(!surface.dc.is_null(), "Cannot create capture DC");
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            };
            let mut data = ptr::null_mut();
            surface.bitmap = CreateDIBSection(
                surface.screen,
                &info,
                DIB_RGB_COLORS,
                &mut data,
                ptr::null_mut(),
                0,
            );
            ensure!(
                !surface.bitmap.is_null() && !data.is_null(),
                "Cannot allocate capture bitmap"
            );
            surface.data = data.cast();
            surface.previous = SelectObject(surface.dc, surface.bitmap);
            ensure!(!surface.previous.is_null(), "Cannot select capture bitmap");
        }
        Ok(surface)
    }
    pub fn fits(&self, r: RECT) -> bool {
        self.rect.left == r.left
            && self.rect.top == r.top
            && self.rect.right == r.right
            && self.rect.bottom == r.bottom
    }
    pub fn capture(self, feedback: bool) -> Result<Frame> {
        let screen = self.screen;
        self.capture_from(screen, feedback, cursor_snapshot)
    }
    fn capture_from(
        mut self,
        source: HDC,
        feedback: bool,
        sample: impl FnOnce() -> Option<CURSORINFO>,
    ) -> Result<Frame> {
        let r = self.rect;
        blit(self.dc, source, r)?;
        self.separate_cursor = sample().and_then(|cur| paint_cursor(self.dc, r, cur, feedback));
        // Complete both BitBlt and DrawIconEx before exposing the DIB to the encoder.
        unsafe { GdiFlush() };
        Ok(Frame {
            width: (r.right - r.left) as u32,
            height: (r.bottom - r.top) as u32,
            pixels: Pixels::Dib(self),
        })
    }
    pub(crate) fn captured_pixels(&self) -> &[u8] {
        // Pixels::Dib uniquely owns this bitmap and DC. A borrowed frame cannot be
        // recycled into capture_from, and no asynchronous GDI writes remain.
        unsafe { std::slice::from_raw_parts(self.data, self.len) }
    }
    pub fn pixels(&mut self) -> &mut [u8] {
        // The owning DC is thread-local. Flush batched writes before accessing the mapped DIB.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.data, self.len)
        }
    }
    pub fn finish(&mut self, pointer: bool) -> Frame {
        if pointer {
            cursor(self.dc, self.rect);
        }
        Frame {
            width: (self.rect.right - self.rect.left) as u32,
            height: (self.rect.bottom - self.rect.top) as u32,
            pixels: Pixels::Bgra(self.pixels().to_vec()),
        }
    }
}
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            if !self.previous.is_null() {
                SelectObject(self.dc, self.previous);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
            if !self.screen.is_null() {
                ReleaseDC(ptr::null_mut(), self.screen);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiated_standard_cursor_leaves_its_pixels_clean() -> Result<()> {
        let rect = RECT {
            right: 96,
            bottom: 48,
            ..Default::default()
        };
        let source = Bitmap::new(rect)?;
        ensure!(unsafe { PatBlt(source.dc, 0, 0, 96, 48, BLACKNESS) } != 0);
        let arrow = unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) };
        ensure!(!arrow.is_null());
        let sample = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            flags: CURSOR_SHOWING,
            hCursor: arrow,
            ptScreenPos: windows_sys::Win32::Foundation::POINT { x: 8, y: 8 },
        };
        let mut last = None;
        for (feedback, visible_pixels) in [(false, true), (true, false), (false, true)] {
            let frame =
                Bitmap::reuse(rect, last.take())?
                    .capture_from(source.dc, feedback, || Some(sample))?;
            let Pixels::Dib(dib) = &frame.pixels else {
                anyhow::bail!("expected captured DIB")
            };
            let painted = dib
                .captured_pixels()
                .chunks_exact(4)
                .any(|p| p[..3] != [0, 0, 0]);
            assert_eq!(
                painted, visible_pixels,
                "captured arrow, feedback={feedback}"
            );
            assert_eq!(dib.separate_cursor, feedback.then_some(CursorShape::Arrow));
            last = Some(frame);
        }
        // A private HCURSOR that looks just like an arrow must retain its true host pixels.
        let private_arrow = unsafe { CopyIcon(arrow) };
        ensure!(!private_arrow.is_null() && private_arrow != arrow);
        let fallback = (|| -> Result<()> {
            for (cur, painted) in [
                (
                    CURSORINFO {
                        hCursor: private_arrow,
                        ..sample
                    },
                    true,
                ),
                (CURSORINFO { flags: 0, ..sample }, false),
                (
                    CURSORINFO {
                        ptScreenPos: windows_sys::Win32::Foundation::POINT { x: -1, y: 8 },
                        ..sample
                    },
                    true,
                ),
            ] {
                let frame =
                    Bitmap::reuse(rect, last.take())?
                        .capture_from(source.dc, true, || Some(cur))?;
                let Pixels::Dib(dib) = &frame.pixels else {
                    anyhow::bail!("expected captured DIB")
                };
                assert_eq!(dib.separate_cursor, None);
                assert_eq!(
                    dib.captured_pixels()
                        .chunks_exact(4)
                        .any(|p| p[..3] != [0, 0, 0]),
                    painted
                );
                last = Some(frame);
            }
            Ok(())
        })();
        unsafe {
            DestroyIcon(private_arrow);
        }
        fallback?;
        Ok(())
    }

    #[test]
    fn memory_dc_resize_reuses_captured_pixels() -> Result<()> {
        let rect = RECT {
            left: 0,
            top: 0,
            right: 320,
            bottom: 180,
        };
        let mut last = None;
        let source = Bitmap::new(rect)?;
        let mut original_address = None;
        let mut encoder =
            crate::codecs::Encoder::new(c"libopenh264", (320, 180), 30, 2000, ptr::null_mut())
                .context("software encoder for the DIB fixture")?;
        let (mut decoder, _) = crate::codecs::Decoder::probe(true, 0)?;
        for edge in [60, 240, 40] {
            unsafe {
                ensure!(PatBlt(source.dc, 0, 0, 320, 180, BLACKNESS) != 0);
                ensure!(PatBlt(source.dc, 0, 0, edge, 180, WHITENESS) != 0);
            }
            let dst = Bitmap::reuse(rect, last.take())?;
            let address = *original_address.get_or_insert(dst.data as *const u8);
            let frame = dst.capture_from(source.dc, false, || None)?;
            let Pixels::Dib(dib) = &frame.pixels else {
                anyhow::bail!("missing DIB")
            };
            let bytes = dib.captured_pixels();
            assert_eq!(bytes.len(), 320 * 180 * 4);
            assert_eq!(bytes[4 * (edge as usize - 1)], 255);
            assert_eq!(bytes[4 * edge as usize], 0);
            assert_eq!(bytes.as_ptr(), address, "capture must reuse the same DIB");
            let (packet, _) = encoder.encode(&frame, edge == 60)?.context("encoded DIB")?;
            let (w, h, _) = decoder.decode(&packet)?.context("decoded DIB")?;
            let (luma, stride) = decoder.luma(w as usize, h as usize).context("DIB luma")?;
            assert!(luma[90 * stride + edge as usize - 8] > 200);
            assert!(luma[90 * stride + edge as usize + 8] < 50);
            last = Some(frame);
        }
        let smaller = RECT {
            right: 160,
            bottom: 100,
            ..rect
        };
        let resized = Bitmap::reuse(smaller, last)?.capture_from(source.dc, false, || None)?;
        assert_eq!((resized.width, resized.height), (160, 100));
        let Pixels::Dib(dib) = resized.pixels else {
            anyhow::bail!("missing resized DIB")
        };
        assert_eq!(dib.captured_pixels().len(), 160 * 100 * 4);
        assert_eq!(dib.captured_pixels()[4 * 40], 0);
        Ok(())
    }
}
