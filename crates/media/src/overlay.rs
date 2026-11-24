//! Create a worker-owned video surface. GStreamer subclasses its HWND, which Win32
//! only permits inside the owning process.
#[cfg(windows)]
mod win {
    use anyhow::{Result, bail};
    use std::{ptr, sync::mpsc, thread, time::Duration};
    use windows_sys::Win32::{
        Foundation::{HWND, RECT},
        Graphics::Gdi::*,
        UI::{HiDpi::*, WindowsAndMessaging::*},
    };

    /// Match the GUI's physical pixel coordinates before creating any windows.
    pub fn init_dpi() {
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
    }

    /// Resolve the GDI device identity from the GUI to the exact DXGI capture monitor.
    pub fn monitor_handle(device: Option<&str>) -> Result<u64> {
        let Some(device) = device.filter(|s| !s.is_empty()) else {
            return Ok(0);
        };
        let mut query = (device.to_string(), 0u64);
        unsafe extern "system" fn visit(
            monitor: HMONITOR,
            _: HDC,
            _: *mut RECT,
            data: isize,
        ) -> i32 {
            unsafe {
                let query = &mut *(data as *mut (String, u64));
                let mut info = MONITORINFOEXW::default();
                info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
                if GetMonitorInfoW(monitor, &mut info.monitorInfo) != 0 {
                    let end = info
                        .szDevice
                        .iter()
                        .position(|c| *c == 0)
                        .unwrap_or(info.szDevice.len());
                    if query
                        .0
                        .eq_ignore_ascii_case(&String::from_utf16_lossy(&info.szDevice[..end]))
                    {
                        query.1 = monitor as u64;
                        return 0;
                    }
                }
                1
            }
        }
        unsafe {
            EnumDisplayMonitors(
                ptr::null_mut(),
                ptr::null(),
                Some(visit),
                &mut query as *mut _ as isize,
            );
        }
        if query.1 == 0 {
            bail!("Display {device} is no longer attached");
        }
        Ok(query.1)
    }

    /// winscreencap addresses a screen by its position in EnumDisplayMonitors.
    pub fn gdi_monitor(index: i32, handle: u64) -> Result<i32> {
        use windows_sys::Win32::Foundation::POINT;
        unsafe extern "system" fn collect(m: HMONITOR, _: HDC, _: *mut RECT, data: isize) -> i32 {
            unsafe { (&mut *(data as *mut Vec<u64>)).push(m as u64) };
            1
        }
        let mut monitors = Vec::<u64>::new();
        unsafe {
            EnumDisplayMonitors(
                ptr::null_mut(),
                ptr::null(),
                Some(collect),
                &mut monitors as *mut _ as isize,
            )
        };
        let selected = if handle != 0 {
            handle
        } else if index >= 0 {
            *monitors
                .get(index as usize)
                .ok_or_else(|| anyhow::anyhow!("Display index {index} is no longer attached"))?
        } else {
            unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) as u64 }
        };
        monitors
            .iter()
            .position(|&m| m == selected)
            .map(|i| i as i32)
            .ok_or_else(|| anyhow::anyhow!("Selected display is no longer attached"))
    }

    /// Create a disabled surface under the GUI's preview HWND and pump its messages.
    pub fn child(parent: usize) -> Result<usize> {
        if parent == 0 {
            return Ok(0);
        }
        let (tx, rx) = mpsc::sync_channel(1);
        thread::spawn(move || unsafe {
            let parent = parent as HWND;
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let mut rect = RECT::default();
            if GetClientRect(parent, &mut rect) == 0 {
                let _ = tx.send(0);
                return;
            }
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                class.as_ptr(),
                ptr::null(),
                WS_CHILD | WS_VISIBLE | WS_DISABLED | WS_CLIPCHILDREN,
                0,
                0,
                rect.right.max(1),
                rect.bottom.max(1),
                parent,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            let _ = tx.send(hwnd as usize);
            if hwnd.is_null() {
                return;
            }
            while IsWindow(hwnd) != 0 && IsWindow(parent) != 0 {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let mut current = RECT::default();
                if GetClientRect(parent, &mut current) != 0
                    && (current.right != rect.right || current.bottom != rect.bottom)
                {
                    SetWindowPos(
                        hwnd,
                        ptr::null_mut(),
                        0,
                        0,
                        current.right,
                        current.bottom,
                        SWP_NOACTIVATE | SWP_NOZORDER,
                    );
                    rect = current;
                }
                thread::sleep(Duration::from_millis(8));
            }
        });
        let hwnd = rx.recv()?;
        if hwnd == 0 {
            bail!("Cannot create a preview surface under the supplied HWND");
        }
        Ok(hwnd)
    }
}
#[cfg(windows)]
pub use win::*;
#[cfg(not(windows))]
pub fn init_dpi() {}
#[cfg(not(windows))]
pub fn monitor_handle(device: Option<&str>) -> anyhow::Result<u64> {
    anyhow::ensure!(device.is_none(), "GDI device names require Windows");
    Ok(0)
}
#[cfg(not(windows))]
pub fn gdi_monitor(_: i32, _: u64) -> anyhow::Result<i32> {
    anyhow::bail!("Desktop capture requires Windows");
}
#[cfg(not(windows))]
pub fn child(parent: usize) -> anyhow::Result<usize> {
    anyhow::ensure!(parent == 0, "An HWND requires Windows");
    Ok(0)
}
