use super::windows::CAPTION_CONTROLS_WIDTH;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::{ClientToScreen, MONITOR_DEFAULTTONULL, MonitorFromWindow, ScreenToClient},
    UI::{
        HiDpi::GetDpiForWindow,
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

pub(super) const HEADER_HEIGHT: f32 = 54.;
const SUBCLASS_ID: usize = 1;

/// Install on the launcher's UI thread. The remote session has different caption controls.
pub(super) fn install(hwnd: HWND) {
    unsafe { SetWindowSubclass(hwnd, Some(home_window_proc), SUBCLASS_ID, 0) };
}

/// Keep Windows' resize borders. Inside the client area the current hit-test point
/// determines the drag target, even when GPUI last saw the mouse over a button.
fn caption_hit(hwnd: HWND, location: LPARAM, fallback: LRESULT) -> LRESULT {
    if fallback != HTCLIENT as LRESULT && fallback != HTCAPTION as LRESULT {
        return fallback;
    }
    let mut point = POINT {
        x: location as i16 as i32,
        y: (location >> 16) as i16 as i32,
    };
    let mut client = RECT::default();
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0
        || unsafe { ScreenToClient(hwnd, &mut point) == 0 || GetClientRect(hwnd, &mut client) == 0 }
    {
        return fallback;
    }
    if point.x < 0 || point.y < 0 || point.x >= client.right || point.y >= client.bottom {
        return unsafe { DefWindowProcW(hwnd, WM_NCHITTEST, 0, location) };
    }
    let scale = dpi as f32 / 96.;
    if point.y < (HEADER_HEIGHT * scale).round() as i32
        && point.x < client.right - (CAPTION_CONTROLS_WIDTH * scale).round() as i32
    {
        HTCAPTION as LRESULT
    } else {
        HTCLIENT as LRESULT
    }
}

unsafe extern "system" fn home_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    drag_monitor: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => {
                return caption_hit(hwnd, lparam, DefSubclassProc(hwnd, msg, wparam, lparam));
            }
            WM_MOVING if drag_monitor == 0 => {
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL);
                SetWindowSubclass(hwnd, Some(home_window_proc), id, monitor as usize);
            }
            WM_MOVE if drag_monitor != 0 => {
                // DWM moves the existing surface. GPUI's WM_MOVE also invalidates the
                // whole layout; it only needs the new origin at a monitor change or release.
                let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONULL) as usize;
                if monitor == drag_monitor {
                    return 0;
                }
                SetWindowSubclass(hwnd, Some(home_window_proc), id, monitor);
            }
            WM_EXITSIZEMOVE | WM_CANCELMODE | WM_CAPTURECHANGED | WM_SIZE | WM_DPICHANGED
            | WM_DISPLAYCHANGE
                if drag_monitor != 0 =>
            {
                SetWindowSubclass(hwnd, Some(home_window_proc), id, 0);
                let mut origin = POINT::default();
                if ClientToScreen(hwnd, &mut origin) != 0 {
                    let position = origin.x as u16 as u32 | ((origin.y as u16 as u32) << 16);
                    SendMessageW(hwnd, WM_MOVE, 0, position as LPARAM);
                }
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(home_window_proc), id);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}
