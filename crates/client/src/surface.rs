mod connection_overlay;
use crate::runtime::Command;
use anyhow::{Result, ensure};
use desk_stream_settings::CursorShape;
use serde_json::json;
use std::{cell::Cell, marker::PhantomData, rc::Rc, sync::Once};
use tokio::sync::mpsc::UnboundedSender;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, RGN_DIFF, ScreenToClient, SetWindowRgn},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::Dialogs::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

// gpui-pre-windows 0.3.9 sends this private accelerator query to the keyboard
// target before dispatching WM_KEYDOWN/WM_SYSKEYDOWN (platform::translate_accelerator).
const WM_GPUI_KEYDOWN: u32 = WM_USER + 8;
const WM_VIDEO_CURSOR: u32 = WM_APP + 7;
const WM_VIDEO_SIZE: u32 = WM_APP + 8;
const VIDEO_CLASS: &str = "DeskStream.VideoSurface";

/// Wake the UI thread on a presented cursor change, independently of the GPUI refresh timer.
pub fn notify_cursor(handle: usize, shape: Option<CursorShape>) {
    post_surface(handle, WM_VIDEO_CURSOR, shape.map_or(0, |s| s as usize), 0);
}

/// Map native pointer coordinates with the geometry of the just-presented display.
pub fn notify_size(handle: usize, width: u32, height: u32) {
    if width > 0 && height > 0 { post_surface(handle, WM_VIDEO_SIZE, width as usize, height as isize); }
}

fn post_surface(handle: usize, message: u32, w: WPARAM, l: LPARAM) {
    let hwnd = handle as HWND;
    let mut process = 0;
    let mut name = [0u16; 64];
    unsafe {
        if hwnd.is_null() || GetWindowThreadProcessId(hwnd, &mut process) == 0
            || process != std::process::id() { return; }
        let len = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32);
        if len > 0 && name[..len as usize].iter().copied().eq(VIDEO_CLASS.encode_utf16()) {
            PostMessageW(hwnd, message, w, l);
        }
    }
}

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
    // d3d11videosink centers a whole-pixel viewport, truncating the scaled
    // extent and then the half-border separately.
    let ratio = vw / vh;
    let (width, height) = if ratio > cw / ch {
        (cw, (cw / ratio).floor())
    } else if ratio < cw / ch {
        ((ch * ratio).floor(), ch)
    } else {
        (cw, ch)
    };
    if width < 1. || height < 1. {
        return None;
    }
    let px = x - ((cw - width) / 2.).floor();
    let py = y - ((ch - height) / 2.).floor();
    if !clamp && (!(0.0..width).contains(&px) || !(0.0..height).contains(&py)) {
        return None;
    }
    Some((
        px.clamp(0., width - 1.) / (width - 1.).max(1.),
        py.clamp(0., height - 1.) / (height - 1.).max(1.),
    ))
}
struct SurfaceData {
    tx: UnboundedSender<Command>,
    size: Cell<(u32, u32)>,
    // A null handle leaves pointer feedback to the cursor already embedded in video.
    remote_cursor: Cell<HCURSOR>,
    cursor_enabled: Cell<bool>,
    arrow: HCURSOR,
    // Only reconcile presses that this video surface forwarded to the host.
    pressed: Cell<usize>,
    releasing: Cell<bool>,
    fullscreen_key_down: Cell<bool>,
    fullscreen_events: std::cell::RefCell<Option<tokio::sync::mpsc::Sender<()>>>,
}

// The low word in a Windows mouse message reports the buttons still held.
const BUTTONS: [(usize, &str); 5] =
    [(1, "left"), (2, "right"), (16, "middle"), (32, "back"), (64, "forward")];

impl SurfaceData {
    fn fullscreen_key(&self, key: usize, down: bool, repeated: bool, modifiers: bool) -> bool {
        if key != usize::from(b'F') { return false; }
        if !down { return self.fullscreen_key_down.replace(false); }
        if repeated { return self.fullscreen_key_down.get(); }
        if !modifiers { return false; }
        self.fullscreen_key_down.set(true);
        self.send(json!({"op":"release"}));
        if let Some(events) = self.fullscreen_events.borrow().as_ref() { let _ = events.try_send(()); }
        true
    }

    fn set_shape(&self, shape: Option<CursorShape>) -> bool {
        let cursor = shape.map_or(std::ptr::null_mut(), system_cursor);
        self.remote_cursor.replace(cursor) != cursor
    }

    fn cursor_at(&self, point: POINT, client: RECT, focused: bool) -> HCURSOR {
        let (w, h) = self.size.get();
        let inside = fitted_point(
            f64::from(point.x), f64::from(point.y),
            (f64::from(client.right), f64::from(client.bottom)),
            (f64::from(w), f64::from(h)), false,
        ).is_some();
        if !inside {
            self.arrow
        } else if !self.cursor_enabled.get() || self.remote_cursor.get().is_null() {
            std::ptr::null_mut()
        } else if focused {
            self.remote_cursor.get()
        } else {
            self.arrow
        }
    }

    /// Metadata can change while the pointer is stationary or belongs to another app.
    /// Only refresh our real hit target (including the media worker's disabled child).
    fn refresh_cursor(&self, hwnd: HWND, restore_arrow: bool) -> bool {
        unsafe {
            if IsWindowVisible(hwnd) == 0 || IsWindowEnabled(hwnd) == 0
                || GetForegroundWindow() != GetAncestor(hwnd, GA_ROOT) {
                return false;
            }
            let mut point = POINT::default();
            if GetCursorPos(&mut point) == 0 { return false; }
            let hit = WindowFromPoint(point);
            if hit != hwnd && IsChild(hwnd, hit) == 0 { return false; }
            let mut rect = RECT::default();
            if GetClientRect(hwnd, &mut rect) == 0 || ScreenToClient(hwnd, &mut point) == 0 {
                return false;
            }
            let cursor = if restore_arrow { self.arrow } else {
                self.cursor_at(point, rect, GetFocus() == hwnd)
            };
            SetCursor(cursor);
            true
        }
    }

    fn send(&self, v: serde_json::Value) {
        let _ = self.tx.send(Command::Remote { payload: v });
    }
    fn release_capture(&self, hwnd: HWND) {
        unsafe {
            if GetCapture() == hwnd {
                self.releasing.set(true);
                ReleaseCapture();
                self.releasing.set(false);
            }
        }
    }
    fn reconcile_move(&self, hwnd: HWND, state: usize) {
        let pressed = self.pressed.get();
        let released = pressed & !state;
        if released == 0 {
            return;
        }
        for (mask, button) in BUTTONS {
            if released & mask != 0 {
                self.send(json!({"op":"button","button":button,"down":false}));
            }
        }
        self.pressed.set(pressed & state);
        if self.pressed.get() == 0 {
            self.release_capture(hwnd);
        }
    }
}

fn system_cursor(shape: CursorShape) -> HCURSOR {
    let id = match shape {
        CursorShape::Arrow => IDC_ARROW,
        CursorShape::IBeam => IDC_IBEAM,
        CursorShape::Wait => IDC_WAIT,
        CursorShape::Cross => IDC_CROSS,
        CursorShape::UpArrow => IDC_UPARROW,
        CursorShape::SizeNwSe => IDC_SIZENWSE,
        CursorShape::SizeNeSw => IDC_SIZENESW,
        CursorShape::SizeWe => IDC_SIZEWE,
        CursorShape::SizeNs => IDC_SIZENS,
        CursorShape::SizeAll => IDC_SIZEALL,
        CursorShape::No => IDC_NO,
        CursorShape::Hand => IDC_HAND,
        CursorShape::AppStarting => IDC_APPSTARTING,
        CursorShape::Help => IDC_HELP,
    };
    // LoadCursorW returns a shared, theme-aware system handle.
    unsafe { LoadCursorW(std::ptr::null_mut(), id) }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct PopupClip {
    surface_size: (i32, i32),
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

pub struct Surface {
    pub hwnd: HWND,
    data: Box<SurfaceData>,
    overlay: std::cell::RefCell<Option<connection_overlay::ConnectionOverlay>>,
    clip: Cell<[Option<PopupClip>; 2]>,
    placement: Cell<Option<(i32, i32, i32, i32)>>,
    _ui_thread: PhantomData<Rc<()>>,
}
impl Surface {
    pub fn new(parent: HWND, tx: UnboundedSender<Command>) -> Result<Self> {
        static CLASS: Once = Once::new();
        let name = wide(VIDEO_CLASS);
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
            remote_cursor: Cell::new(std::ptr::null_mut()),
            cursor_enabled: Cell::new(false),
            arrow: system_cursor(CursorShape::Arrow),
            pressed: Cell::new(0),
            releasing: Cell::new(false),
            fullscreen_key_down: Cell::new(false),
            fullscreen_events: Default::default(),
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
            overlay: std::cell::RefCell::new(connection_overlay::ConnectionOverlay::new(hwnd)
                .inspect_err(|e| eprintln!("Connection overlay: {e}")).ok()),
            clip: Cell::new([None, None]),
            placement: Cell::new(None),
            _ui_thread: PhantomData,
        })
    }
    pub fn fullscreen_shortcuts(&self) -> tokio::sync::mpsc::Receiver<()> {
        let (send, receive) = tokio::sync::mpsc::channel(1);
        self.data.fullscreen_events.replace(Some(send));
        receive
    }
    pub fn set_video(&self, w: u32, h: u32, shape: Option<CursorShape>, interactive: bool) {
        let resized = w != 0 && h != 0 && self.data.size.replace((w, h)) != (w, h);
        let changed = self.data.set_shape(shape);
        let enabled_changed = self.data.cursor_enabled.replace(interactive) != interactive;
        if changed || enabled_changed || resized {
            self.data.refresh_cursor(self.hwnd, false);
        }
    }
    /// Expose GPUI's menu under the native video child without resizing the video viewport.
    pub fn place_with_popups(&self, x: i32, y: i32, w: i32, h: i32, popups: [Option<(i32, i32, i32, i32)>; 2]) {
        let clips = popups.map(|popup| popup.and_then(|(left, top, width, height)| {
            let left = left - x;
            let top = top - y;
            let right = (left + width).min(w);
            let bottom = (top + height).min(h);
            let (left, top) = (left.max(0), top.max(0));
            (left < right && top < bottom).then_some(PopupClip {
                surface_size: (w, h), left, top, right, bottom,
            })
        }));
        unsafe {
            let restore_focus = clips == [None, None] && (self.clip.get() != [None, None] || IsWindowVisible(self.hwnd) == 0);
            if self.clip.get() != clips {
                if clips != [None, None] {
                    self.data.refresh_cursor(self.hwnd, true);
                    let full = CreateRectRgn(0, 0, w, h);
                    let subtracted = !full.is_null() && clips.iter().flatten().all(|c| {
                        let hole = CreateRectRgn(c.left, c.top, c.right, c.bottom);
                        if hole.is_null() { return false; }
                        let ok = CombineRgn(full, full, hole, RGN_DIFF) != 0;
                        DeleteObject(hole);
                        ok
                    });
                    let installed = subtracted && SetWindowRgn(self.hwnd, full, 1) != 0;
                    // Windows owns the region only after a successful SetWindowRgn.
                    if !installed {
                        if !full.is_null() { DeleteObject(full); }
                        self.hide();
                        return;
                    }
                    EnableWindow(self.hwnd, 0);
                } else {
                    if SetWindowRgn(self.hwnd, std::ptr::null_mut(), 1) == 0 {
                        self.hide();
                        return;
                    }
                    EnableWindow(self.hwnd, 1);
                }
                self.clip.set(clips);
            }
            let bounds = (x, y, w, h);
            if self.placement.get() != Some(bounds) && SetWindowPos(
                self.hwnd,
                std::ptr::null_mut(),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW,
            ) != 0 {
                self.placement.set(Some(bounds));
            }
            if restore_focus && GetForegroundWindow() == GetAncestor(self.hwnd, GA_ROOT) {
                SetFocus(self.hwnd);
                self.data.refresh_cursor(self.hwnd, false);
            }
        }
    }
    pub fn connection_overlay(&self, text: Option<&str>, width: i32, height: i32, scale: f32) {
        if let Some(overlay) = self.overlay.borrow_mut().as_mut() {
            overlay.update(text, width, height, scale);
        }
    }
    pub fn hide(&self) {
        self.placement.set(None);
        self.connection_overlay(None, 0, 0, 1.);
        self.data.refresh_cursor(self.hwnd, true);
        self.data.cursor_enabled.set(false);
        self.data.remote_cursor.set(std::ptr::null_mut());
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) == (&*self.data as *const SurfaceData) as isize {
                self.data.refresh_cursor(self.hwnd, true);
                DestroyWindow(self.hwnd);
            }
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
            // Zero tells GPUI that an accelerator consumed the key. Our video
            // child forwards the original Win32 message, including its scan/Alt bits.
            WM_GPUI_KEYDOWN => return 1,
            WM_VIDEO_SIZE => {
                if w > 0 && l > 0 { data.size.set((w as u32, l as u32)); }
                return 0;
            }
            WM_VIDEO_CURSOR => {
                let shape = u8::try_from(w).ok().and_then(CursorShape::from_code);
                if data.set_shape(shape) && data.cursor_enabled.get() {
                    data.refresh_cursor(hwnd, false);
                }
                return 0;
            }
            WM_SETCURSOR if l as u16 == HTCLIENT as u16 => {
                // DefWindowProc also forwards this from the renderer's child HWND.
                return data.refresh_cursor(hwnd, false) as LRESULT;
            }
            WM_SETFOCUS => { data.refresh_cursor(hwnd, false); }
            WM_KILLFOCUS | WM_CANCELMODE => {
                data.refresh_cursor(hwnd, true);
                data.pressed.set(0);
                data.send(json!({"op":"release"}));
                data.release_capture(hwnd);
            }
            WM_CAPTURECHANGED if !data.releasing.get() => {
                data.pressed.set(0);
                data.send(json!({"op":"release"}));
            }
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => {
                if w == usize::from(b'F') {
                    let pressed = |k: u16| GetKeyState(i32::from(k)) < 0;
                    let shortcut = pressed(VK_CONTROL) && pressed(VK_MENU) && !pressed(VK_SHIFT) && !pressed(VK_LWIN) && !pressed(VK_RWIN);
                    if data.fullscreen_key(w, matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN), l as u32 & (1 << 30) != 0, shortcut) { return 0; }
                }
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
                if msg == WM_MOUSEMOVE {
                    // Recover a missed up before its next position can drag the desktop.
                    data.reconcile_move(hwnd, w);
                }
                let mut rect = RECT::default();
                GetClientRect(hwnd, &mut rect);
                let (vw, vh) = data.size.get();
                let x = f64::from(l as u16 as i16);
                let y = f64::from((l as u32 >> 16) as u16 as i16);
                // Windows stops sending WM_SETCURSOR during capture; pointer coordinates
                // still clamp for the remote drag while the local arrow crosses black bars.
                if msg == WM_MOUSEMOVE && GetCapture() == hwnd
                    && GetForegroundWindow() == GetAncestor(hwnd, GA_ROOT) {
                    SetCursor(data.cursor_at(POINT { x: x as i32, y: y as i32 }, rect, GetFocus() == hwnd));
                }
                let point = fitted_point(
                    x,
                    y,
                    (rect.right as f64, rect.bottom as f64),
                    (vw as f64, vh as f64),
                    GetCapture() == hwnd,
                );
                if let Some((nx, ny)) = point {
                    data.send(json!({"op":"point","x":nx,"y":ny}));
                }
                if msg == WM_MOUSEMOVE || (down && point.is_none()) {
                    return 0;
                }
                let (mask, button) = match msg {
                    WM_LBUTTONDOWN | WM_LBUTTONUP => BUTTONS[0],
                    WM_RBUTTONDOWN | WM_RBUTTONUP => BUTTONS[1],
                    WM_MBUTTONDOWN | WM_MBUTTONUP => BUTTONS[2],
                    _ if w >> 16 == 1 => BUTTONS[3],
                    _ => BUTTONS[4],
                };
                if down {
                    if GetFocus() != hwnd {
                        SetFocus(hwnd);
                    }
                    // Recapturing even the same HWND can notify it synchronously and
                    // release other buttons still held in a multi-button drag.
                    if GetCapture() != hwnd {
                        SetCapture(hwnd);
                    }
                    data.pressed.set(data.pressed.get() | mask);
                } else {
                    // An up terminates its press even if resize removed the mapped area.
                    data.pressed.set(data.pressed.get() & !mask);
                }
                data.send(json!({"op":"button","button":button,"down":down}));
                if !down && data.pressed.get() == 0 {
                    data.release_capture(hwnd);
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
pub fn pick_files(owner: HWND) -> Vec<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut file = vec![0u16; 32768];
    let title = wide("选择要发送的文件");
    let mut open = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFile: file.as_mut_ptr(),
        nMaxFile: file.len() as u32,
        lpstrTitle: title.as_ptr(),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER | OFN_ALLOWMULTISELECT,
        ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut open) } == 0 {
        return Vec::new();
    }
    let mut parts = file.split(|c| *c == 0).take_while(|p| !p.is_empty()).map(std::ffi::OsString::from_wide);
    let Some(first) = parts.next() else { return Vec::new() };
    let path = std::path::PathBuf::from(first);
    let mut names = parts.peekable();
    if names.peek().is_none() { vec![path] } else { names.map(|name| path.join(name)).collect() }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_chord_consumes_its_repeat_and_keyup_once() {
        let (tx, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let surface = Surface::new(HWND_MESSAGE, tx).unwrap();
        let mut events = surface.fullscreen_shortcuts();
        let key = |down, repeated, modifiers| surface.data.fullscreen_key(b'F'.into(), down, repeated, modifiers);
        assert!(!key(true, false, false));
        assert!(!key(true, true, true)); // Modifiers changed while an ordinary remote F was held.
        assert!(!key(false, false, false));
        assert!(key(true, false, true));
        assert!(key(true, true, true));
        assert!(key(false, false, false));
        assert_eq!(events.try_recv(), Ok(()));
        assert!(events.try_recv().is_err());
        assert!(matches!(commands.try_recv(), Ok(Command::Remote {payload}) if payload["op"] == "release"));
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn posted_cursor_updates_follow_the_pointer_between_video_frames() {
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let surface = Surface::new(HWND_MESSAGE, tx).unwrap();
        let rect = RECT { left: 0, top: 0, right: 1000, bottom: 1000 };
        let video = POINT { x: 500, y: 500 };
        let bar = POINT { x: 500, y: 20 };
        let arrow = system_cursor(CursorShape::Arrow);
        let observed = |point, focused| surface.data.cursor_at(point, rect, focused);
        let post = |shape| unsafe {
            notify_cursor(surface.hwnd as usize, shape);
            let mut msg = MSG::default();
            assert_ne!(PeekMessageW(&mut msg, surface.hwnd, WM_VIDEO_CURSOR, WM_VIDEO_CURSOR, PM_REMOVE), 0);
            DispatchMessageW(&msg);
        };
        surface.set_video(1920, 1080, None, true);
        assert!(observed(video, true).is_null()); // A legacy frame supplies its own cursor.
        assert!(observed(video, false).is_null());
        for shape in [CursorShape::SizeWe, CursorShape::IBeam, CursorShape::Hand] {
            post(Some(shape)); // No new video size or frame refresh.
            assert_eq!(observed(video, true), system_cursor(shape));
            assert_eq!(observed(bar, true), arrow);
            assert_eq!(observed(video, false), arrow);
        }
        post(None);
        assert!(observed(video, true).is_null());
        surface.set_video(1920, 1080, None, false);
        post(Some(CursorShape::SizeNs)); // Stale traffic while secure, disconnected or in a menu.
        assert!(observed(video, true).is_null());
        assert_eq!(observed(bar, true), arrow);
        surface.hide();
        assert!(surface.data.remote_cursor.get().is_null());
    }

    #[test]
    fn gpui_windows_pump_forwards_queued_video_key_presses_and_releases() {
        let platform = gpui_kit::platform::current_platform(true);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let surface = Surface::new(HWND_MESSAGE, tx).unwrap();
        let hwnd = surface.hwnd;
        let keys: [(u32, u16, u32); 8] = [
            (WM_KEYDOWN, VK_F8, 0x00420001),
            (WM_KEYUP, VK_F8, 0xc0420001),
            (WM_KEYDOWN, VK_CONTROL, 0x011d0001),
            (WM_KEYDOWN, VK_A, 0x001e0001),
            (WM_KEYUP, VK_A, 0xc01e0001),
            (WM_KEYUP, VK_CONTROL, 0xc11d0001),
            (WM_SYSKEYDOWN, VK_MENU, 0x20380001),
            (WM_SYSKEYUP, VK_MENU, 0xc0380001),
        ];
        // The same GPUI platform loop as the visible client dispatches these messages.
        // Only our message-only HWND receives them; no physical keys or focus changes.
        platform.run(Box::new(move || unsafe {
            for (msg, vk, bits) in keys {
                assert_ne!(PostMessageW(hwnd, msg, usize::from(vk), bits as isize), 0);
            }
            PostQuitMessage(0);
        }));
        let mut received = Vec::new();
        while let Ok(Command::Remote { payload }) = rx.try_recv() {
            assert_eq!(payload["op"], "key");
            received.push((
                payload["vk"].as_u64().unwrap(),
                payload["down"].as_bool().unwrap(),
            ));
        }
        assert_eq!(
            received,
            [
                (119, true), (119, false), (163, true), (65, true),
                (65, false), (163, false), (164, true), (164, false),
            ]
        );
    }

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
            // This up never requests focus or capture and addresses only the fixture.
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

    #[test]
    fn first_and_last_visible_pixels_match_integer_d3d11_letterbox_and_pillarbox() {
        // D3D11's centered viewport is 1000x562 at y=218 or 562x1000 at x=218.
        for (client, video, first, last, border) in [
            (
                (1000., 999.),
                (1920., 1080.),
                (0., 218.),
                (999., 779.),
                (0., 217.),
            ),
            (
                (999., 1000.),
                (1080., 1920.),
                (218., 0.),
                (779., 999.),
                (217., 0.),
            ),
        ] {
            assert_eq!(
                fitted_point(first.0, first.1, client, video, false),
                Some((0., 0.))
            );
            assert_eq!(
                fitted_point(last.0, last.1, client, video, false),
                Some((1., 1.))
            );
            assert_eq!(fitted_point(border.0, border.1, client, video, false), None);
            assert_eq!(
                fitted_point(border.0, border.1, client, video, true),
                Some((0., 0.))
            );
        }
    }

    #[test]
    fn drag_ends_after_resize_or_when_windows_reports_button_already_up() {
        use windows_sys::Win32::System::{
            StationsAndDesktops::{
                CloseDesktop, CreateDesktopW, GetThreadDesktop, SetThreadDesktop,
            },
            Threading::GetCurrentThreadId,
        };
        std::thread::spawn(|| unsafe {
            // This thread's window and mouse capture belong to a private, never-displayed desktop.
            let previous = GetThreadDesktop(GetCurrentThreadId());
            let name = wide(&format!("DeskStream-mouse-{}", uuid::Uuid::new_v4()));
            let desktop = CreateDesktopW(
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                GENERIC_ALL,
                std::ptr::null(),
            );
            assert!(!desktop.is_null());
            assert_ne!(SetThreadDesktop(desktop), 0);
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let surface = Surface::new(HWND_MESSAGE, tx).unwrap();
            let hwnd = surface.hwnd;
            // A delayed hit-test from an inactive video child must leave the current cursor alone.
            let beam = LoadCursorW(std::ptr::null_mut(), IDC_IBEAM);
            let old = SetCursor(beam);
            SendMessageW(hwnd, WM_SETCURSOR, hwnd as usize, HTCLIENT as isize);
            let observed = GetCursor();
            SetCursor(old);
            assert_eq!(observed, beam, "inactive video surface changed the cursor");
            let resize = |extent| {
                assert_ne!(
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        0,
                        0,
                        extent,
                        extent,
                        SWP_NOACTIVATE | SWP_NOZORDER
                    ),
                    0
                );
            };
            let records = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| {
                let mut records = Vec::new();
                while let Ok(Command::Remote { payload }) = rx.try_recv() {
                    records.push(payload);
                }
                records
            };
            let center = 500 | (500 << 16);
            for resized in [true, false] {
                resize(1000);
                SendMessageW(hwnd, WM_LBUTTONDOWN, 1, center);
                assert!(
                    records(&mut rx).contains(&json!({"op":"button","button":"left","down":true}))
                );
                if resized {
                    resize(1);
                    SendMessageW(hwnd, WM_LBUTTONUP, 0, 0);
                } else {
                    SendMessageW(hwnd, WM_MOUSEMOVE, 0, center);
                }
                assert_eq!(
                    records(&mut rx).first(),
                    Some(&json!({"op":"button","button":"left","down":false}))
                );
                assert_ne!(GetCapture(), hwnd);
            }
            // Recover only the missing left up while a chord's right button remains held.
            SendMessageW(hwnd, WM_LBUTTONDOWN, 1, center);
            SendMessageW(hwnd, WM_RBUTTONDOWN, 3, center);
            let presses = records(&mut rx);
            assert!(!presses.iter().any(|p| p["op"] == "release"), "{presses:?}");
            SendMessageW(hwnd, WM_MOUSEMOVE, 2, center);
            let events = records(&mut rx);
            assert_eq!(events.len(), 2, "{events:?}");
            assert_eq!(
                events[0],
                json!({"op":"button","button":"left","down":false})
            );
            assert_eq!(events[1]["op"], "point");
            assert_eq!(GetCapture(), hwnd);
            // Windows may cancel an active move/size operation via this message.
            SendMessageW(hwnd, WM_CANCELMODE, 0, 0);
            assert_eq!(records(&mut rx), [json!({"op":"release"})]);
            assert_ne!(GetCapture(), hwnd);
            drop(surface);
            assert_ne!(SetThreadDesktop(previous), 0);
            assert_ne!(CloseDesktop(desktop), 0);
        })
        .join()
        .unwrap();
    }
}
