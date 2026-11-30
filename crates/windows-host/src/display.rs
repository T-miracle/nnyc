use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, mem::size_of, ptr};
use windows_sys::Win32::Graphics::Gdi::*;

use crate::{
    topology::{Config, source_name, target_name},
    wide,
};

/// Physical-pixel desktop and primary bounds used by the loopback console provider.
/// Thread DPI awareness is restored before returning to the caller.
pub fn console_display_bounds() -> Option<([i64; 4], [i64; 4])> {
    metrics_with_awareness(
        windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    )
}

/// TightVNC 2.8 uses a system-DPI-aware manifest. Its coordinates can differ
/// from per-monitor measurements during a console or display transition.
pub fn console_provider_bounds() -> Option<([i64; 4], [i64; 4])> {
    metrics_with_awareness(windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_SYSTEM_AWARE)
}

fn metrics_with_awareness(
    context: windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT,
) -> Option<([i64; 4], [i64; 4])> {
    use windows_sys::Win32::UI::{
        HiDpi::SetThreadDpiAwarenessContext,
        WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
            SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        },
    };
    unsafe {
        let previous = SetThreadDpiAwarenessContext(context);
        if previous.is_null() {
            return None;
        }
        let metric = |index| i64::from(GetSystemMetrics(index));
        let (left, top) = (metric(SM_XVIRTUALSCREEN), metric(SM_YVIRTUALSCREEN));
        let desktop = [
            left,
            top,
            left + metric(SM_CXVIRTUALSCREEN),
            top + metric(SM_CYVIRTUALSCREEN),
        ];
        let primary = [0, 0, metric(SM_CXSCREEN), metric(SM_CYSCREEN)];
        SetThreadDpiAwarenessContext(previous);
        Some((desktop, primary))
    }
}

/// Current display modes report physical pixels independently of the caller's DPI.
/// This query uses the desktop adapters already attached to the physical console.
pub fn console_mode_bounds() -> Option<([i64; 4], [i64; 4])> {
    let mut desktop = [i64::MAX, i64::MAX, i64::MIN, i64::MIN];
    let mut primary = None;
    for index in 0..64 {
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        if unsafe { EnumDisplayDevicesW(ptr::null(), index, &mut device, 0) } == 0 {
            break;
        }
        if device.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP == 0
            || device.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER != 0
        {
            continue;
        }
        let mut mode = devmode();
        if unsafe {
            EnumDisplaySettingsW(device.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode)
        } == 0
        {
            return None;
        }
        let position = unsafe { mode.Anonymous1.Anonymous2.dmPosition };
        let (x, y) = (i64::from(position.x), i64::from(position.y));
        let rect = [
            x,
            y,
            x + i64::from(mode.dmPelsWidth),
            y + i64::from(mode.dmPelsHeight),
        ];
        if rect[2] <= x || rect[3] <= y {
            return None;
        }
        desktop = [
            desktop[0].min(x),
            desktop[1].min(y),
            desktop[2].max(rect[2]),
            desktop[3].max(rect[3]),
        ];
        if device.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE != 0 {
            primary = Some(rect);
        }
    }
    Some((desktop, primary?))
}

/// A single display-power request on connection. The normal Windows idle policy
/// resumes immediately and Windows continues to own authentication.
pub fn wake_display() -> bool {
    use windows_sys::Win32::System::Power::{ES_DISPLAY_REQUIRED, SetThreadExecutionState};
    unsafe { SetThreadExecutionState(ES_DISPLAY_REQUIRED) != 0 }
}

#[cfg(test)]
mod display_wake_tests {
    #[test]
    #[ignore = "sends one display wake request to the interactive Windows computer"]
    fn native_display_geometry_and_wake_request() {
        let (desktop, primary) =
            super::console_display_bounds().expect("physical display geometry");
        assert!(primary[2] > primary[0] && primary[3] > primary[1]);
        assert!(desktop[0] <= primary[0] && desktop[1] <= primary[1]);
        assert!(desktop[2] >= primary[2] && desktop[3] >= primary[3]);
        assert!(
            super::wake_display(),
            "Windows rejected the display power request"
        );
        println!("virtual desktop {desktop:?}, primary {primary:?}, wake accepted");
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Monitor {
    pub id: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    #[serde(default)]
    pub current_hz: u32,
    pub virtual_display: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

impl Monitor {
    /// Highest advertised rate at the captured resolution, including the active mode.
    pub fn max_refresh_hz(&self, modes: &[Mode]) -> u32 {
        modes
            .iter()
            .filter(|m| (m.width, m.height) == (self.width, self.height))
            .map(|m| m.hz)
            .fold(self.current_hz, u32::max)
    }
}

fn devmode() -> DEVMODEW {
    DEVMODEW {
        dmSize: size_of::<DEVMODEW>() as u16,
        ..Default::default()
    }
}

fn current(id: &str) -> Result<DEVMODEW> {
    let mut dm = devmode();
    ensure!(
        unsafe { EnumDisplaySettingsW(wide(id).as_ptr(), ENUM_CURRENT_SETTINGS, &mut dm) } != 0,
        "monitor is unavailable: {id}"
    );
    Ok(dm)
}

/// Return GDI capture sources. A source mirrored onto a physical target is never marked private.
pub fn monitors() -> Result<Vec<Monitor>> {
    let config = Config::active()?;
    let mut result: Vec<Monitor> = Vec::new();
    for path in &config.paths {
        let id = source_name(path)?;
        let virtual_display = crate::topology::virtual_output(path);
        if let Some(existing) = result.iter_mut().find(|m| m.id == id) {
            existing.virtual_display &= virtual_display;
            continue;
        }
        let dm = current(&id)?;
        let position = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
        let name = target_name(path)
            .ok()
            .map(|(_, s)| s)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| id.clone());
        result.push(Monitor {
            id,
            name,
            x: position.x,
            y: position.y,
            width: dm.dmPelsWidth,
            height: dm.dmPelsHeight,
            current_hz: dm.dmDisplayFrequency,
            primary: position.x == 0 && position.y == 0,
            virtual_display,
        });
    }
    Ok(result)
}

pub fn modes(id: &str) -> Result<Vec<Mode>> {
    let active = current(id)?;
    let id = wide(id);
    let mut distinct = BTreeSet::new();
    for i in 0.. {
        let mut dm = devmode();
        if unsafe { EnumDisplaySettingsW(id.as_ptr(), i, &mut dm) } == 0 {
            break;
        }
        if dm.dmBitsPerPel == active.dmBitsPerPel && dm.dmPelsWidth > 0 && dm.dmPelsHeight > 0 {
            distinct.insert(Mode {
                width: dm.dmPelsWidth,
                height: dm.dmPelsHeight,
                hz: dm.dmDisplayFrequency,
            });
        }
    }
    Ok(distinct.into_iter().collect())
}

pub(crate) fn change_mode(id: &str, desired: Mode) -> Result<()> {
    ensure!(
        modes(id)?.contains(&desired),
        "Windows does not list this display mode"
    );
    let mut dm = current(id)?;
    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY;
    dm.dmPelsWidth = desired.width;
    dm.dmPelsHeight = desired.height;
    dm.dmDisplayFrequency = desired.hz;
    for flags in [CDS_TEST, 0] {
        let rc = unsafe {
            ChangeDisplaySettingsExW(wide(id).as_ptr(), &dm, ptr::null_mut(), flags, ptr::null())
        };
        ensure!(
            rc == DISP_CHANGE_SUCCESSFUL,
            "ChangeDisplaySettingsEx returned {rc}"
        );
    }
    let effective = current(id)?;
    ensure!(
        (
            effective.dmPelsWidth,
            effective.dmPelsHeight,
            effective.dmDisplayFrequency
        ) == (desired.width, desired.height, desired.hz),
        "Windows applied a different display mode"
    );
    Ok(())
}
