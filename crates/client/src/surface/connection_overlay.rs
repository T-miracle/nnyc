use super::wide;
use anyhow::{Result, ensure};
use std::{ptr, sync::Once};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW,
    UI::WindowsAndMessaging::*,
};

pub(super) struct ConnectionOverlay {
    hwnd: HWND,
    font: HFONT,
    font_px: i32,
    bounds: Option<(i32, i32, i32, i32)>,
    text: String,
    visible: bool,
}

impl ConnectionOverlay {
    /// A click-through child stays attached to the video surface, including its menu clipping region.
    pub fn new(video: HWND) -> Result<Self> {
        static CLASS: Once = Once::new();
        let name = wide("DeskStream.ConnectionOverlay");
        unsafe {
            let instance = GetModuleHandleW(ptr::null());
            CLASS.call_once(|| {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(overlay_proc),
                    hInstance: instance,
                    lpszClassName: name.as_ptr(),
                    ..Default::default()
                });
            });
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE,
                name.as_ptr(),
                ptr::null(),
                WS_CHILD | WS_DISABLED,
                0,
                0,
                0,
                0,
                video,
                ptr::null_mut(),
                instance,
                ptr::null(),
            );
            ensure!(
                !hwnd.is_null(),
                "连接信息面板创建失败：{}",
                std::io::Error::last_os_error()
            );
            if SetLayeredWindowAttributes(hwnd, 0, 222, LWA_ALPHA) == 0 {
                let err = std::io::Error::last_os_error();
                DestroyWindow(hwnd);
                return Err(err.into());
            }
            Ok(Self {
                hwnd,
                font: ptr::null_mut(),
                font_px: 0,
                bounds: None,
                text: String::new(),
                visible: false,
            })
        }
    }

    pub fn update(&mut self, text: Option<&str>, width: i32, height: i32, scale: f32) {
        let px = |v: f32| (v * scale).round() as i32;
        let (w, h, margin) = (px(122.), px(137.), px(11.));
        let Some(text) = text.filter(|_| width >= w + margin && height >= h + margin) else {
            if self.visible {
                unsafe {
                    ShowWindow(self.hwnd, SW_HIDE);
                }
                self.visible = false;
            }
            return;
        };
        let bounds = (width - w - margin, height - h - margin, w, h);
        unsafe {
            let font_px = px(12.);
            if self.font_px != font_px {
                let font = CreateFontW(
                    -font_px,
                    0,
                    0,
                    0,
                    FW_MEDIUM as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET.into(),
                    OUT_DEFAULT_PRECIS.into(),
                    CLIP_DEFAULT_PRECIS.into(),
                    ANTIALIASED_QUALITY.into(),
                    0,
                    wide("Microsoft YaHei UI").as_ptr(),
                );
                if !font.is_null() {
                    SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, font as isize);
                    if !self.font.is_null() {
                        DeleteObject(self.font);
                    }
                    self.font = font;
                    self.font_px = font_px;
                }
            }
            if self.bounds.map(|(_, _, a, b)| (a, b)) != Some((w, h)) {
                let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, px(8.), px(8.));
                if !rgn.is_null() && SetWindowRgn(self.hwnd, rgn, 0) == 0 {
                    DeleteObject(rgn);
                }
            }
            if self.text != text {
                SetWindowTextW(self.hwnd, wide(text).as_ptr());
                self.text.clear();
                self.text.push_str(text);
                InvalidateRect(self.hwnd, ptr::null(), 0);
            }
            if self.bounds != Some(bounds) || !self.visible {
                SetWindowPos(
                    self.hwnd,
                    ptr::null_mut(),
                    bounds.0,
                    bounds.1,
                    w,
                    h,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
                );
                self.bounds = Some(bounds);
                self.visible = true;
            }
        }
    }
}

impl Drop for ConnectionOverlay {
    fn drop(&mut self) {
        // Windows destroys the child with the video HWND; the application owns only the font.
        if !self.font.is_null() {
            unsafe {
                DeleteObject(self.font);
            }
        }
    }
}

unsafe extern "system" fn overlay_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => HTTRANSPARENT as LRESULT,
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                let mut rect = RECT::default();
                GetClientRect(hwnd, &mut rect);
                SetDCBrushColor(dc, 0x00251d17);
                FillRect(dc, &rect, GetStockObject(DC_BRUSH));
                let font = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as HFONT;
                let previous = SelectObject(
                    dc,
                    if font.is_null() {
                        GetStockObject(DEFAULT_GUI_FONT)
                    } else {
                        font
                    },
                );
                SetTextColor(dc, 0x00f5f2ee);
                SetBkMode(dc, TRANSPARENT as i32);
                let mut content = [0u16; 384];
                let n = GetWindowTextW(hwnd, content.as_mut_ptr(), content.len() as i32);
                let pad = rect.right / 16;
                let inset_y = rect.bottom / 25;
                let row = (rect.bottom - 2 * inset_y) / 8;
                for (i, line) in content[..n as usize].split(|ch| *ch == 10).enumerate() {
                    let top = inset_y + i as i32 * row;
                    let mut bounds = RECT {
                        left: pad,
                        top,
                        right: rect.right - pad,
                        bottom: top + row,
                    };
                    DrawTextW(
                        dc,
                        line.as_ptr(),
                        line.len() as i32,
                        &mut bounds,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    );
                }
                SelectObject(dc, previous);
                EndPaint(hwnd, &ps);
                0
            }
            _ => DefWindowProcW(hwnd, msg, w, l),
        }
    }
}
