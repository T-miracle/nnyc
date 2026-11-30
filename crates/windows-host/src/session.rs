use anyhow::{Context, Result, bail, ensure};
use std::{
    io,
    mem::size_of,
    ptr, thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, WAIT_OBJECT_0, WAIT_TIMEOUT},
    System::{RemoteDesktop::*, Shutdown::LockWorkStation, StationsAndDesktops::*, Threading::*},
};

use crate::{read_wide, wide};

#[derive(Debug, Copy, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopState {
    Interactive,
    Locked,
    SignIn,
    SecureDesktop,
    InactiveSession,
    ProtectedOrUnavailable,
}

impl DesktopState {
    /// Desktop transitions eligible for the installed console helper, never normal user capture.
    pub fn native_console(self) -> bool {
        matches!(self, Self::Locked | Self::SignIn | Self::SecureDesktop)
    }
}

const ACTIVE: WTS_CONNECTSTATE_CLASS = WTSActive;
/// Identify the Windows account running this host, including when it has several DeskStream profiles.
pub fn current_user_sid() -> Result<String> {
    use windows_sys::Win32::{Foundation::LocalFree, Security::{Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser}};
    unsafe {
        let mut token = ptr::null_mut();
        ensure!(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) != 0, "无法查询 Windows 用户身份");
        let mut buffer = [0usize; 64];
        let mut used = 0;
        let ok = GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), size_of_val(&buffer) as u32, &mut used);
        CloseHandle(token);
        ensure!(ok != 0 && used as usize >= size_of::<TOKEN_USER>(), "无法读取 Windows 用户身份");
        let mut result = ptr::null_mut();
        ensure!(ConvertSidToStringSidW((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut result) != 0, "无法读取用户 SID");
        let mut len = 0;
        while *result.add(len) != 0 { len += 1; }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(result, len));
        LocalFree(result.cast());
        Ok(sid)
    }
}
fn classify(
    console: bool,
    state: Option<(WTS_CONNECTSTATE_CLASS, i32)>,
    default_desktop: bool,
) -> DesktopState {
    match (console, state) {
        (false, _) => DesktopState::InactiveSession,
        (true, Some((ACTIVE, 0))) => DesktopState::Locked,
        (true, Some((ACTIVE, 1))) if default_desktop => DesktopState::Interactive,
        (true, Some((s, _))) if s != WTSActive => DesktopState::InactiveSession,
        _ => DesktopState::ProtectedOrUnavailable,
    }
}

fn current_console() -> bool {
    let mut id = 0;
    unsafe {
        ProcessIdToSessionId(GetCurrentProcessId(), &mut id) != 0
            && id != 0
            && id == WTSGetActiveConsoleSessionId()
    }
}

/// Grant I/O only on the default desktop in the current physical-console session.
pub fn desktop_state() -> DesktopState {
    unsafe {
        let console = current_console();
        let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        let denied = desktop.is_null() && io::Error::last_os_error().raw_os_error() == Some(5);
        let name = if desktop.is_null() {
            String::new()
        } else {
            let mut name = [0u16; 128];
            let mut written = 0;
            let ok = GetUserObjectInformationW(
                desktop,
                UOI_NAME,
                name.as_mut_ptr().cast(),
                size_of_val(&name) as u32,
                &mut written,
            );
            CloseDesktop(desktop);
            if ok != 0 { read_wide(&name) } else { String::new() }
        };
        let state = session_state().ok();
        let authenticated = console_username(WTSGetActiveConsoleSessionId()).ok().map(|s| !s.is_empty());
        classify_native(console, state, &name, denied, authenticated)
    }
}

fn classify_native(console: bool, state: Option<(WTS_CONNECTSTATE_CLASS, i32)>, name: &str, denied: bool, authenticated: Option<bool>) -> DesktopState {
    if !console { return DesktopState::InactiveSession; }
    if name.eq_ignore_ascii_case("winlogon") && authenticated == Some(false) {
        return DesktopState::SignIn;
    }
    if authenticated == Some(true) && state == Some((WTSActive, 1))
        && (name.eq_ignore_ascii_case("winlogon") || denied) {
        return DesktopState::SecureDesktop;
    }
    classify(console, state, name.eq_ignore_ascii_case("default"))
}

/// Empty means Windows has a sign-in session with no authenticated user. Query failure is distinct.
pub fn console_username(session: u32) -> Result<String> {
    unsafe {
        let mut data = ptr::null_mut();
        let mut bytes = 0;
        ensure!(WTSQuerySessionInformationW(ptr::null_mut(), session, WTSUserName, &mut data, &mut bytes) != 0,
            "Windows console user query failed");
        let result = if data.is_null() || bytes < 2 { String::new() } else {
            read_wide(std::slice::from_raw_parts(data, (bytes / 2) as usize))
        };
        WTSFreeMemory(data.cast());
        Ok(result)
    }
}

#[cfg(test)]
#[test]
fn native_desktops_do_not_authorize_an_unlocked_default_desktop() {
    let classify = |console, state, name, denied, user| classify_native(console, Some(state), name, denied, Some(user));
    assert_eq!(classify(true, (WTSConnected, 0), "Winlogon", false, false), DesktopState::SignIn);
    assert_eq!(classify(true, (WTSActive, 0), "Default", false, true), DesktopState::Locked);
    assert_eq!(classify(true, (WTSActive, 1), "Winlogon", false, true), DesktopState::SecureDesktop);
    assert_eq!(classify(true, (WTSActive, 1), "", true, true), DesktopState::SecureDesktop);
    assert_eq!(classify(true, (WTSActive, 1), "Default", false, true), DesktopState::Interactive);
    assert!(!classify(false, (WTSActive, 0), "Winlogon", false, false).native_console());
    assert!(!classify(true, (WTSActive, 1), "Other", false, true).native_console());
}

pub fn interactive_desktop() -> bool {
    desktop_state() == DesktopState::Interactive
}
fn session_state() -> Result<(WTS_CONNECTSTATE_CLASS, i32)> {
    unsafe {
        let mut data = ptr::null_mut();
        let mut bytes = 0;
        ensure!(
            WTSQuerySessionInformationW(
                ptr::null_mut(),
                WTS_CURRENT_SESSION,
                WTSSessionInfoEx,
                &mut data,
                &mut bytes
            ) != 0,
            "WTS session query failed: {}",
            io::Error::last_os_error()
        );
        let result = if !data.is_null() && bytes as usize >= size_of::<WTSINFOEXW>() {
            let state = &*data.cast::<WTSINFOEXW>();
            (state.Level == 1).then(|| {
                let info = state.Data.WTSInfoExLevel1;
                (info.SessionState, info.SessionFlags)
            })
        } else {
            None
        };
        WTSFreeMemory(data.cast());
        result.context("Windows returned unknown WTS lock state")
    }
}

/// LockWorkStation is asynchronous. A rejected/unknown lock must never expose physical displays.
pub(crate) fn lock_confirmed() -> Result<()> {
    ensure!(
        current_console(),
        "display recovery waits for the owning Windows console session"
    );
    if session_state()?.1 == 0 {
        return Ok(());
    }
    ensure!(
        unsafe { LockWorkStation() } != 0,
        "Windows declined lock: {}",
        io::Error::last_os_error()
    );
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        if current_console() && session_state().is_ok_and(|(_, flags)| flags == 0) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
    bail!("Windows lock has not been confirmed; display recovery is pending")
}

/// A stopped or crashed launcher signals shutdown, allowing the user process to recover its displays.
pub fn service_stop_requested(name: &str) -> Result<bool> {
    ensure!(
        name.strip_prefix(r"Global\DeskStreamStop-")
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
            .is_some(),
        "invalid service stop event name"
    );
    unsafe {
        let handle = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide(name).as_ptr());
        if handle.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
                return Ok(true);
            }
            return Err(error.into());
        }
        let status = WaitForSingleObject(handle, 0);
        let error = io::Error::last_os_error();
        CloseHandle(handle);
        match status {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_an_unlocked_default_console_desktop_accepts_io() {
        assert_eq!(
            classify(true, Some((ACTIVE, 1)), true),
            DesktopState::Interactive
        );
        assert_eq!(
            classify(true, Some((ACTIVE, 1)), false),
            DesktopState::ProtectedOrUnavailable
        );
        assert_eq!(
            classify(true, None, true),
            DesktopState::ProtectedOrUnavailable
        );
        assert_eq!(
            classify(true, Some((ACTIVE, 0)), true),
            DesktopState::Locked
        );
        assert_eq!(
            classify(false, Some((WTSActive, 1)), true),
            DesktopState::InactiveSession
        );
    }
}
