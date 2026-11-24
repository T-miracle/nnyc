use crate::runtime::Command;
use anyhow::{Result, ensure};
use serde_json::json;
use std::{cell::Cell, marker::PhantomData, rc::Rc, sync::Once};
use tokio::sync::mpsc::UnboundedSender;
use windows_sys::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::Dialogs::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

pub fn fitted_point(
    x: f64,
    y: f64,
    client: (f64, f64),
    video: (f64, f64),
    clamp: bool,
) -> Option<(f64, f64)> {
    let (cw, ch) = client;
    let (vw, vh) = video;
    if cw <= 1. || ch <= 1. || vw <= 0. || vh <= 0. {
        return None;
    }
    let scale = (cw / vw).min(ch / vh);
    let width = vw * scale;
    let height = vh * scale;
    let nx = (x - (cw - width) / 2.) / (width - 1.).max(1.);
    let ny = (y - (ch - height) / 2.) / (height - 1.).max(1.);
    if !clamp && (!(0.0..=1.0).contains(&nx) || !(0.0..=1.0).contains(&ny)) {
        return None;
    }
    Some((nx.clamp(0., 1.), ny.clamp(0., 1.)))
}
struct SurfaceData {
    tx: UnboundedSender<Command>,
    size: Cell<(u32, u32)>,
    releasing: Cell<bool>,
}
impl SurfaceData {
    fn send(&self, v: serde_json::Value) {
        let _ = self.tx.send(Command::Remote { payload: v });
    }
}
pub struct Surface {
    pub hwnd: HWND,
    data: Box<SurfaceData>,
    _ui_thread: PhantomData<Rc<()>>,
}
impl Surface {
    pub fn new(parent: HWND, tx: UnboundedSender<Command>) -> Result<Self> {
        static CLASS: Once = Once::new();
        let name = wide("DeskStream.VideoSurface");
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        CLASS.call_once(|| unsafe {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance,
                lpszClassName: name.as_ptr(),
                ..Default::default()
            };
            RegisterClassW(&wc);
        });
        let data = Box::new(SurfaceData {
            tx,
            size: Cell::new((1920, 1080)),
            releasing: Cell::new(false),
        });
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                name.as_ptr(),
                std::ptr::null(),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                parent,
                std::ptr::null_mut(),
                instance,
                (&*data as *const SurfaceData).cast(),
            )
        };
        ensure!(
            !hwnd.is_null(),
            "创建视频窗口失败：{}",
            std::io::Error::last_os_error()
        );
        Ok(Self {
            hwnd,
            data,
            _ui_thread: PhantomData,
        })
    }
    pub fn set_video(&self, w: u32, h: u32) {
        if w != 0 && h != 0 {
            self.data.size.set((w, h));
        }
    }
    pub fn place(&self, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            SetWindowPos(
                self.hwnd,
                std::ptr::null_mut(),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
            );
        }
    }
    pub fn hide(&self) {
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.hwnd);
        }
    }
}
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(l as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const SurfaceData;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, w, l);
        }
        let data = &*ptr;
        match msg {
            WM_SETCURSOR => {
                SetCursor(std::ptr::null_mut());
                return 1;
            }
            WM_KILLFOCUS | WM_CANCELMODE => data.send(json!({"op":"release"})),
            WM_CAPTURECHANGED if !data.releasing.get() => data.send(json!({"op":"release"})),
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
                let extended = (l as u32 & (1 << 24)) != 0;
                let vk = match w as u32 {
                    0x10 => {
                        if ((l as u32 >> 16) & 255) == 0x36 {
                            0xa1
                        } else {
                            0xa0
                        }
                    }
                    0x11 => {
                        if extended {
                            0xa3
                        } else {
                            0xa2
                        }
                    }
                    0x12 => {
                        if extended {
                            0xa5
                        } else {
                            0xa4
                        }
                    }
                    n => n,
                };
                data.send(json!({"op":"key","vk":vk,"extended":extended,"down":msg==WM_KEYDOWN||msg==WM_SYSKEYDOWN}));
                return 0;
            }
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP
            | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let down = matches!(
                    msg,
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
                );
                let up = matches!(
                    msg,
                    WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP
                );
                let mut rect = RECT::default();
                GetClientRect(hwnd, &mut rect);
                let (vw, vh) = data.size.get();
                let x = f64::from(l as u16 as i16);
                let y = f64::from((l as u32 >> 16) as u16 as i16);
                if let Some((nx, ny)) = fitted_point(
                    x,
                    y,
                    (rect.right as f64, rect.bottom as f64),
                    (vw as f64, vh as f64),
                    GetCapture() == hwnd,
                ) {
                    data.send(json!({"op":"point","x":nx,"y":ny}));
                    if down || up {
                        let name = match msg {
                            WM_LBUTTONDOWN | WM_LBUTTONUP => "left",
                            WM_RBUTTONDOWN | WM_RBUTTONUP => "right",
                            WM_MBUTTONDOWN | WM_MBUTTONUP => "middle",
                            _ => {
                                if w >> 16 == 1 {
                                    "back"
                                } else {
                                    "forward"
                                }
                            }
                        };
                        if down {
                            SetFocus(hwnd);
                            SetCapture(hwnd);
                        }
                        data.send(json!({"op":"button","button":name,"down":down}));
                        if up && w & 0x73 == 0 {
                            data.releasing.set(true);
                            ReleaseCapture();
                            data.releasing.set(false);
                        }
                    }
                }
                return 0;
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let delta = (w >> 16) as u16 as i16;
                data.send(json!({"op":"wheel","dx":if msg==WM_MOUSEHWHEEL{delta}else{0},"dy":if msg==WM_MOUSEWHEEL{delta}else{0}}));
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
pub fn pick_file(owner: HWND) -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut file = vec![0u16; 32768];
    let title = wide("选择要发送的文件");
    let mut open = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut open) } == 0 {
        return None;
    }
    let n = file.iter().position(|c| *c == 0)?;
    Some(std::ffi::OsString::from_wide(&file[..n]).into())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_only_video_window_translates_input_and_focus_loss() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let surface = Surface::new(HWND_MESSAGE, tx).unwrap();
        let send = |msg, w, l| unsafe { SendMessageW(surface.hwnd, msg, w, l) };
        let mut expect = |expected| {
            let Ok(Command::Remote { payload }) = rx.try_recv() else {
                panic!("expected a remote input event");
            };
            assert_eq!(payload, expected);
        };

        // SendMessageW addresses only this invisible window. No input injection, activation, or capture.
        for (msg, vk, scan, extended, expected_vk) in [
            (WM_KEYDOWN, VK_CONTROL, 0x1d, false, VK_LCONTROL),
            (WM_KEYDOWN, VK_SHIFT, 0x36, false, VK_RSHIFT),
            (WM_KEYDOWN, VK_A, 0x1e, false, VK_A),
            (WM_KEYUP, VK_A, 0x1e, false, VK_A),
            (WM_KEYUP, VK_SHIFT, 0x36, false, VK_RSHIFT),
            (WM_KEYUP, VK_CONTROL, 0x1d, false, VK_LCONTROL),
            (WM_KEYDOWN, VK_SHIFT, 0x2a, false, VK_LSHIFT),
            (WM_KEYUP, VK_SHIFT, 0x2a, false, VK_LSHIFT),
            (WM_KEYDOWN, VK_CONTROL, 0x1d, true, VK_RCONTROL),
            (WM_KEYUP, VK_CONTROL, 0x1d, true, VK_RCONTROL),
            (WM_SYSKEYDOWN, VK_MENU, 0x38, false, VK_LMENU),
            (WM_SYSKEYUP, VK_MENU, 0x38, false, VK_LMENU),
            (WM_SYSKEYDOWN, VK_MENU, 0x38, true, VK_RMENU),
            (WM_SYSKEYUP, VK_MENU, 0x38, true, VK_RMENU),
            (WM_KEYDOWN, VK_RETURN, 0x1c, false, VK_RETURN),
            (WM_KEYUP, VK_RETURN, 0x1c, false, VK_RETURN),
            (WM_KEYDOWN, VK_RETURN, 0x1c, true, VK_RETURN),
            (WM_KEYUP, VK_RETURN, 0x1c, true, VK_RETURN),
        ] {
            let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
            let bits =
                1 | (scan << 16) | (u32::from(extended) << 24) | if down { 0 } else { 0xc000_0000 };
            send(msg, usize::from(vk), bits as isize);
            expect(json!({"op":"key","vk":expected_vk,"extended":extended,"down":down}));
        }
        for (msg, delta, dx, dy) in [
            (WM_MOUSEHWHEEL, -120i16, -120, 0),
            (WM_MOUSEWHEEL, 30i16, 0, 30),
        ] {
            send(msg, usize::from(delta as u16) << 16, 0);
            expect(json!({"op":"wheel","dx":dx,"dy":dy}));
        }
        send(WM_KILLFOCUS, 0, 0);
        expect(json!({"op":"release"}));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn message_only_video_window_filters_borders_and_maps_side_buttons() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let surface = Surface::new(HWND_MESSAGE, tx).unwrap();
        let center = 500 | (500 << 16);
        unsafe {
            assert_ne!(
                SetWindowPos(
                    surface.hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    1000,
                    1000,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE
                ),
                0
            );
            SendMessageW(surface.hwnd, WM_MOUSEMOVE, 0, 500 | (50 << 16));
        }
        assert!(rx.try_recv().is_err(), "letterbox click-through");
        for (number, name) in [(1usize, "back"), (2usize, "forward")] {
            // A held left button makes the real window procedure preserve existing capture.
            // This message never requests focus or capture and addresses only the fixture.
            unsafe { SendMessageW(surface.hwnd, WM_XBUTTONUP, (number << 16) | 1, center) };
            let Ok(Command::Remote { payload: point }) = rx.try_recv() else {
                panic!("expected pointer position");
            };
            assert_eq!(point["op"], "point");
            assert!((point["x"].as_f64().unwrap() - 0.5).abs() < 0.002);
            assert!((point["y"].as_f64().unwrap() - 0.5).abs() < 0.002);
            let Ok(Command::Remote { payload: button }) = rx.try_recv() else {
                panic!("expected side button");
            };
            assert_eq!(button, json!({"op":"button","button":name,"down":false}));
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn maps_visible_pixels_and_ignores_letterbox() {
        assert_eq!(
            fitted_point(500., 50., (1000., 1000.), (1920., 1080.), false),
            None
        );
        let (x, y) = fitted_point(500., 500., (1000., 1000.), (1920., 1080.), false).unwrap();
        assert!((x - 0.5).abs() < 0.002 && (y - 0.5).abs() < 0.002);
    }
}
