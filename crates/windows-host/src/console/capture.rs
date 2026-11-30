use super::{Geometry, Input, Patch, Response};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{mem::size_of, ptr};
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{POINT, RECT},
    Graphics::Gdi::*,
    System::{StationsAndDesktops::*, Threading::GetCurrentThreadId},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

/// Owned by a windowless IPC thread. Drop the bitmap before restoring its desktop.
#[derive(Default)]
pub(super) struct Capture {
    bitmap: Option<Bitmap>,
    desktop: Option<Desktop>,
    last_pixels: Vec<u8>,
    last_frame: Option<std::time::Instant>,
    device: String,
    stage: Option<crate::DesktopState>,
}

struct Desktop {
    original: HDESK,
    input: HDESK,
}
impl Desktop {
    fn bind() -> Result<Self> {
        require_locked_console()?;
        let access = DESKTOP_READOBJECTS
            | DESKTOP_WRITEOBJECTS
            | DESKTOP_CREATEWINDOW
            | DESKTOP_SWITCHDESKTOP
            | DESKTOP_JOURNALPLAYBACK;
        let input = unsafe { OpenInputDesktop(0, 0, access) };
        ensure!(
            !input.is_null(),
            "Windows 登录桌面暂不可用 ({})",
            std::io::Error::last_os_error()
        );
        let original = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
        let desktop = Self { original, input };
        // Windows may show LockApp on Default while WTS still reports Locked.
        // Attach to the actual input desktop; its name is not an unlock signal.
        ensure!(
            unsafe { SetThreadDesktop(input) } != 0,
            "无法进入 Windows 登录桌面"
        );
        Ok(desktop)
    }

    fn current(&self) -> bool {
        let mut receiving = 0i32;
        let mut length = 0;
        unsafe {
            GetUserObjectInformationW(
                self.input,
                UOI_IO,
                (&mut receiving as *mut i32).cast(),
                size_of::<i32>() as u32,
                &mut length,
            ) != 0
                && receiving != 0
        }
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        unsafe {
            SetThreadDesktop(self.original);
            CloseDesktop(self.input);
        }
    }
}

/// Bind only the current physical login, lock, or UAC desktop. Ordinary unlocked
/// desktop capture stays with the unelevated user process.
fn require_locked_console() -> Result<()> {
    ensure!(
        crate::desktop_state().native_console(),
        "Windows 锁屏已结束或实体会话正在切换"
    );
    Ok(())
}

fn selected_rect(device: &str) -> Result<RECT> {
    unsafe extern "system" fn enumerate(
        monitor: HMONITOR,
        _: HDC,
        _: *mut RECT,
        data: isize,
    ) -> i32 {
        let list = unsafe { &mut *(data as *mut Vec<(String, RECT, bool)>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(monitor, (&mut info as *mut MONITORINFOEXW).cast()) } != 0 {
            list.push((
                crate::read_wide(&info.szDevice),
                info.monitorInfo.rcMonitor,
                info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            ));
        }
        1
    }
    let mut list: Vec<(String, RECT, bool)> = Vec::new();
    ensure!(
        unsafe {
            EnumDisplayMonitors(
                ptr::null_mut(),
                ptr::null(),
                Some(enumerate),
                (&mut list as *mut _) as isize,
            )
        } != 0,
        "无法查询登录屏显示器"
    );
    let selected = list
        .iter()
        .find(|(name, _, _)| name == device)
        .or_else(|| list.iter().find(|(_, _, primary)| *primary))
        .or_else(|| list.first());
    selected
        .map(|(_, rect, _)| *rect)
        .ok_or_else(|| anyhow::anyhow!("Windows 没有活动显示器"))
}

struct Bitmap {
    source: HDC,
    target: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    pixels: *mut u8,
    rect: RECT,
    geometry: Geometry,
}
impl Bitmap {
    fn new(rect: RECT) -> Result<Self> {
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        ensure!(
            width > 0 && height > 0 && width <= 16384 && height <= 16384,
            "登录屏尺寸无效"
        );
        let scale = (1920.0 / width as f64).min(1200.0 / height as f64).min(1.0);
        let (w, h) = (
            (width as f64 * scale).round() as u32,
            (height as f64 * scale).round() as u32,
        );
        let mut bitmap = Self {
            source: ptr::null_mut(),
            target: ptr::null_mut(),
            bitmap: ptr::null_mut(),
            previous: ptr::null_mut(),
            pixels: ptr::null_mut(),
            rect,
            geometry: Geometry {
                id: Uuid::new_v4(),
                canvas: [w, h],
                monitor: [0, 0, w, h],
            },
        };
        unsafe {
            bitmap.source = GetDC(ptr::null_mut());
            ensure!(!bitmap.source.is_null(), "无法读取 Windows 登录屏");
            bitmap.target = CreateCompatibleDC(bitmap.source);
            ensure!(!bitmap.target.is_null(), "无法创建登录屏画布");
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            };
            let mut bits = ptr::null_mut();
            bitmap.bitmap = CreateDIBSection(
                bitmap.source,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                ptr::null_mut(),
                0,
            );
            ensure!(
                !bitmap.bitmap.is_null() && !bits.is_null(),
                "无法分配登录屏画布"
            );
            bitmap.pixels = bits.cast();
            bitmap.previous = SelectObject(bitmap.target, bitmap.bitmap);
            ensure!(!bitmap.previous.is_null(), "无法选中登录屏画布");
            SetStretchBltMode(bitmap.target, HALFTONE);
            SetBrushOrgEx(bitmap.target, 0, 0, ptr::null_mut());
        }
        Ok(bitmap)
    }

    fn pixels(&mut self) -> Result<Vec<u8>> {
        let [w, h] = self.geometry.canvas;
        let r = self.rect;
        ensure!(
            unsafe {
                StretchBlt(
                    self.target,
                    0,
                    0,
                    w as i32,
                    h as i32,
                    self.source,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SRCCOPY | CAPTUREBLT,
                )
            } != 0,
            "读取 Windows 登录屏失败 ({})",
            std::io::Error::last_os_error()
        );
        unsafe {
            GdiFlush();
        }
        let bgra = unsafe { std::slice::from_raw_parts(self.pixels, w as usize * h as usize * 4) };
        let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
        for pixel in bgra.chunks_exact(4) {
            rgb.extend_from_slice(&[pixel[2], pixel[1], pixel[0]]);
        }
        Ok(rgb)
    }
}
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            if !self.previous.is_null() {
                SelectObject(self.target, self.previous);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.target.is_null() {
                DeleteDC(self.target);
            }
            if !self.source.is_null() {
                ReleaseDC(ptr::null_mut(), self.source);
            }
        }
    }
}

impl Capture {
    pub fn frame(&mut self, device: &str, incremental: bool) -> Result<Response> {
        ensure!(device.len() <= 128, "显示器名称过长");
        require_locked_console()?;
        let stage = crate::desktop_state();
        if self.stage != Some(stage) || self
            .desktop
            .as_ref()
            .is_none_or(|desktop| !desktop.current())
        {
            self.bitmap = None;
            self.desktop = None;
            self.last_pixels.clear();
            self.last_frame = None;
            self.desktop = Some(Desktop::bind()?);
            self.stage = Some(stage);
            crate::wake_display();
        }
        let rect = selected_rect(device)?;
        self.device = device.to_owned();
        if self.bitmap.as_ref().is_none_or(|b| {
            (b.rect.left, b.rect.top, b.rect.right, b.rect.bottom)
                != (rect.left, rect.top, rect.right, rect.bottom)
        }) {
            self.bitmap = Some(Bitmap::new(rect)?);
            self.last_pixels.clear();
        }
        let bitmap = self.bitmap.as_mut().unwrap();
        let rgb = bitmap.pixels()?;
        require_locked_console()?;
        ensure!(self.stage == Some(crate::desktop_state()), "Windows 正在切换桌面");
        ensure!(
            self.desktop.as_ref().unwrap().current(),
            "Windows 正在切换桌面"
        );
        let geometry = bitmap.geometry;
        self.encode_pixels(rgb, geometry, incremental)
    }

    /// Encode only authenticated captured pixels. This separate seam also permits synthetic performance checks.
    fn encode_pixels(&mut self, rgb: Vec<u8>, geometry: Geometry, incremental: bool) -> Result<Response> {
        if rgb == self.last_pixels
            && self
                .last_frame
                .is_some_and(|time| time.elapsed().as_secs() < 1)
        {
            return Ok(Response::success());
        }
        let [w, h] = geometry.canvas;
        let patch = if incremental && self.last_pixels.len() == rgb.len() {
            encode_patch(&self.last_pixels, &rgb, w, h)?
        } else { None };
        let mut jpeg = Vec::new();
        for quality in [92, 85, 75, 60].into_iter().take(if patch.is_some() { 0 } else { 4 }) {
            jpeg.clear();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality).encode(
                &rgb,
                w,
                h,
                image::ExtendedColorType::Rgb8,
            )?;
            if jpeg.len() <= 600 * 1024 {
                break;
            }
        }
        ensure!(jpeg.len() <= 600 * 1024, "登录屏画面超过传输上限");
        self.last_pixels = rgb;
        self.last_frame = Some(std::time::Instant::now());
        Ok(Response {
            ok: true,
            message: String::new(),
            geometry: Some(geometry),
            jpeg: patch.is_none().then(|| STANDARD.encode(jpeg)),
            patch,
        })
    }

    pub fn input(&self, layout: Uuid, input: Input) -> Result<()> {
        require_locked_console()?;
        ensure!(self.stage == Some(crate::desktop_state()), "Windows 正在切换桌面");
        let bitmap = self
            .bitmap
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("等待登录屏首帧"))?;
        ensure!(
            bitmap.geometry.id == layout && self.desktop.as_ref().is_some_and(|d| d.current()),
            "登录屏已切换，请等待新画面"
        );
        let actual = selected_rect(&self.device)?;
        ensure!(
            (actual.left, actual.top, actual.right, actual.bottom)
                == (
                    bitmap.rect.left,
                    bitmap.rect.top,
                    bitmap.rect.right,
                    bitmap.rect.bottom
                ),
            "显示布局已改变，请等待新画面"
        );
        let events = match input {
            Input::Key { symbol } => key_events(symbol)?,
            Input::Click { x, y } => {
                let r = bitmap.rect;
                let absolute = POINT {
                    x: r.left + (i64::from(x) * i64::from(r.right - r.left - 1) / 65535) as i32,
                    y: r.top + (i64::from(y) * i64::from(r.bottom - r.top - 1) / 65535) as i32,
                };
                let (left, top, width, height) = unsafe {
                    (
                        GetSystemMetrics(SM_XVIRTUALSCREEN),
                        GetSystemMetrics(SM_YVIRTUALSCREEN),
                        GetSystemMetrics(SM_CXVIRTUALSCREEN),
                        GetSystemMetrics(SM_CYVIRTUALSCREEN),
                    )
                };
                ensure!(width > 1 && height > 1, "登录屏尺寸已失效");
                let x = (i64::from(absolute.x - left) * 65535 / i64::from(width - 1)) as i32;
                let y = (i64::from(absolute.y - top) * 65535 / i64::from(height - 1)) as i32;
                [
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    MOUSEEVENTF_LEFTDOWN,
                    MOUSEEVENTF_LEFTUP,
                ]
                .map(|flags| INPUT {
                    r#type: INPUT_MOUSE,
                    Anonymous: INPUT_0 {
                        mi: MOUSEINPUT {
                            dx: x,
                            dy: y,
                            dwFlags: flags,
                            ..Default::default()
                        },
                    },
                })
                .to_vec()
            }
        };
        // Recheck immediately before dispatch, after coordinate/key preparation.
        require_locked_console()?;
        ensure!(self.stage == Some(crate::desktop_state()) && self.desktop.as_ref().is_some_and(|d| d.current()), "Windows 正在切换桌面");
        ensure!(
            unsafe {
                SendInput(
                    events.len() as u32,
                    events.as_ptr(),
                    size_of::<INPUT>() as i32,
                )
            } == events.len() as u32,
            "Windows 未接收登录屏输入 ({})",
            std::io::Error::last_os_error()
        );
        Ok(())
    }
}

/// Tiny credential-field changes should not wait behind another full-screen JPEG.
/// The caller advances this baseline only after the preceding picture was acknowledged.
fn encode_patch(previous: &[u8], current: &[u8], width: u32, height: u32) -> Result<Option<Patch>> {
    use image::ImageEncoder;
    let stride = width as usize * 3;
    let mut left = width;
    let mut right = 0;
    let mut top = height;
    let mut bottom = 0;
    for (y, (old, new)) in previous.chunks_exact(stride).zip(current.chunks_exact(stride)).enumerate() {
        if old == new { continue; }
        let first = old.chunks_exact(3).zip(new.chunks_exact(3)).position(|(a,b)| a != b).unwrap() as u32;
        let last = old.chunks_exact(3).zip(new.chunks_exact(3)).rposition(|(a,b)| a != b).unwrap() as u32;
        left = left.min(first);
        right = right.max(last + 1);
        top = top.min(y as u32);
        bottom = y as u32 + 1;
        if u64::from(right - left) * u64::from(bottom - top) > 128 * 1024 { return Ok(None); }
    }
    // A one-pixel heartbeat proves continued painting without resending a static wallpaper.
    if left == width { (left, top, right, bottom) = (0, 0, 1, 1); }
    let (w, h) = (right - left, bottom - top);
    let mut pixels = Vec::with_capacity((w * h * 3) as usize);
    for y in top..bottom {
        let start = y as usize * stride + left as usize * 3;
        pixels.extend_from_slice(&current[start..start + w as usize * 3]);
    }
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(&mut png,
        image::codecs::png::CompressionType::Fast, image::codecs::png::FilterType::Sub)
        .write_image(&pixels, w, h, image::ExtendedColorType::Rgb8)?;
    if png.len() > 192 * 1024 { return Ok(None); }
    Ok(Some(Patch { x: left, y: top, png: STANDARD.encode(png) }))
}

#[cfg(test)]
mod picture_tests {
    use super::*;

    #[test]
    fn small_secure_desktop_changes_send_lossless_patches() -> Result<()> {
        let geometry = Geometry { id: Uuid::new_v4(), canvas: [1920, 1080], monitor: [0, 0, 1920, 1080] };
        let mut pixels = Vec::with_capacity(1920 * 1080 * 3);
        for y in 0..1080 { for x in 0..1920 {
            pixels.extend_from_slice(&[(x / 8) as u8, (y / 5) as u8, ((x + y) / 11) as u8]);
        }}
        let mut capture = Capture::default();
        let start = std::time::Instant::now();
        let first = capture.encode_pixels(pixels.clone(), geometry, false)?;
        eprintln!("full login fixture: {} bytes, {} ms", first.jpeg.as_ref().unwrap().len(), start.elapsed().as_millis());
        for y in 510..526 { for x in 940..956 {
            pixels[(y * 1920 + x) * 3..(y * 1920 + x) * 3 + 3].copy_from_slice(&[255, 255, 255]);
        }}
        let start = std::time::Instant::now();
        let update = capture.encode_pixels(pixels, geometry, true)?;
        assert!(update.patch.is_some(), "a small key echo still retransmits the entire login picture");
        let patch = update.patch.unwrap();
        assert!(update.jpeg.is_none() && patch.png.len() < 4096);
        assert_eq!((patch.x, patch.y), (940, 510));
        let decoded = image::load_from_memory(&STANDARD.decode(&patch.png)?)?.into_rgb8();
        assert_eq!(decoded.dimensions(), (16, 16));
        assert!(decoded.pixels().all(|p| p.0 == [255, 255, 255]));
        eprintln!("small login update: {} bytes, {} us", patch.png.len(), start.elapsed().as_micros());
        Ok(())
    }
}

/// Complete key strokes keep modifiers from remaining pressed after a disconnection.
fn key_events(symbol: u32) -> Result<Vec<INPUT>> {
    let vk = match symbol {
        0xff08 => VK_BACK,
        0xff09 => VK_TAB,
        0xff0d => VK_RETURN,
        0xff1b => VK_ESCAPE,
        0xff50 => VK_HOME,
        0xff51 => VK_LEFT,
        0xff52 => VK_UP,
        0xff53 => VK_RIGHT,
        0xff54 => VK_DOWN,
        0xff57 => VK_END,
        0xffff => VK_DELETE,
        0x30..=0x39 => symbol as u16,
        _ => 0,
    };
    let keyboard = |vk, scan, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    };
    if vk != 0 {
        let extended = if matches!(
            vk,
            VK_HOME | VK_LEFT | VK_UP | VK_RIGHT | VK_DOWN | VK_END | VK_DELETE
        ) {
            KEYEVENTF_EXTENDEDKEY
        } else {
            0
        };
        return Ok(vec![
            keyboard(vk, 0, extended),
            keyboard(vk, 0, extended | KEYEVENTF_KEYUP),
        ]);
    }
    let scalar = if symbol & 0xff000000 == 0x01000000 {
        symbol & 0x00ffffff
    } else {
        symbol
    };
    let character = char::from_u32(scalar)
        .filter(|c| !c.is_control())
        .ok_or_else(|| anyhow::anyhow!("不支持的登录屏按键"))?;
    let mut utf16 = [0u16; 2];
    Ok(character
        .encode_utf16(&mut utf16)
        .iter()
        .flat_map(|unit| {
            [
                keyboard(0, *unit, KEYEVENTF_UNICODE),
                keyboard(0, *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP),
            ]
        })
        .collect())
}
