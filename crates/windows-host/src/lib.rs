//! Windows adapters run only inside an enrolled user's interactive session.
#![cfg(windows)]

mod display;
mod driver;
mod input;
mod privacy;
mod session;
mod topology;
mod watchdog;
#[doc(hidden)]
pub use watchdog::watch_display;

pub use display::{Mode, Monitor, modes, monitors};
pub use input::{InputState, clipboard_get, clipboard_set};
pub use privacy::DisplayGuard;
pub use session::{DesktopState, desktop_state, interactive_desktop, service_stop_requested};
pub use topology::{has_privacy_display, privacy_display_report};

/// Resolve the installer-owned directory using Windows' Known Folder API in either process role.
pub fn installed_directory() -> anyhow::Result<std::path::PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, ptr};
    use windows_sys::Win32::{
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_ProgramFilesX64, SHGetKnownFolderPath},
    };
    let mut raw = ptr::null_mut();
    let rc =
        unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFilesX64, 0, ptr::null_mut(), &mut raw) };
    let dir = if rc >= 0 && !raw.is_null() {
        unsafe {
            (0..32768)
                .position(|i| *raw.add(i) == 0)
                .map(|len| PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(raw, len))))
        }
    } else {
        None
    };
    unsafe {
        CoTaskMemFree(raw.cast());
    }
    let dir = dir.ok_or_else(|| anyhow::anyhow!("Windows Program Files unavailable"))?;
    Ok(dir.canonicalize()?.join("DeskStream"))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn read_wide(s: &[u16]) -> String {
    String::from_utf16_lossy(&s[..s.iter().position(|v| *v == 0).unwrap_or(s.len())])
}
