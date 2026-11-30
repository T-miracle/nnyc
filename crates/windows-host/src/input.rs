use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeSet, mem::size_of, ptr};
use windows_sys::Win32::{
    Foundation::RECT,
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW},
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        Input::KeyboardAndMouse::*,
        WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId},
    },
};

use crate::interactive_desktop;

fn allowed() -> Result<()> {
    ensure!(
        interactive_desktop(),
        "remote I/O is paused on the locked or protected desktop"
    );
    Ok(())
}

fn submit(input: INPUT) -> Result<()> {
    allowed()?;
    ensure!(
        unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) } == 1,
        "Windows declined SendInput (desktop or integrity boundary)"
    );
    Ok(())
}

fn key_input(vk: u16, down: bool, extended: bool) -> INPUT {
    let mut flags = if down { 0 } else { KEYEVENTF_KEYUP };
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    // Use the destination application's layout for OEM keys. A zero thread ID selects
    // the calling thread's layout when there is no foreground window.
    let mapped = unsafe {
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), ptr::null_mut());
        MapVirtualKeyExW(u32::from(vk), MAPVK_VK_TO_VSC_EX, GetKeyboardLayout(thread))
    };
    let scan = match mapped {
        // Pause uses an E1 sequence. The legacy SysRq mapping (54) is not the
        // extended Print Screen make code. Leave these cases to the virtual-key path.
        _ if vk == VK_PAUSE || (vk == VK_SNAPSHOT && extended && mapped == 0x54) => 0,
        0x01..=0xff | 0xe001..=0xe0ff => (mapped & 0xff) as u16,
        _ => 0,
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn mouse_input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn button_flags(name: &str, down: bool) -> Result<(u32, u32)> {
    let (press, release, data) = match name {
        "left" => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        "middle" => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        "right" => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        "back" => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
        "forward" => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
        _ => bail!("unknown mouse button"),
    };
    Ok((if down { press } else { release }, data))
}

fn absolute_axis(
    value: f64,
    origin: i32,
    span: u32,
    desktop_min: i64,
    desktop_max: i64,
) -> Result<i32> {
    ensure!(
        (0.0..=1.0).contains(&value) && span > 0 && desktop_max > desktop_min,
        "invalid pointer coordinates"
    );
    let pixel = i64::from(origin) + (value * f64::from(span - 1)).round() as i64 - desktop_min;
    let width = desktop_max - desktop_min;
    if width == 1 {
        return Ok(0);
    }
    // Target the center of the chosen pixel in the 65536-unit absolute coordinate space.
    Ok((((pixel * 2 + 1) * 32768 / width).clamp(0, 65535)) as i32)
}

/// Look up only the live GDI rectangles needed by SendInput. Re-querying each time
/// handles hotplug and resolution changes without fetching target names or modes.
fn absolute_point(id: &str, x: f64, y: f64) -> Result<(i32, i32)> {
    struct Geometry<'a> {
        id: &'a str,
        selected: Option<RECT>,
        desktop: RECT,
    }
    unsafe extern "system" fn visit(
        monitor: HMONITOR,
        _: HDC,
        rect: *mut RECT,
        data: isize,
    ) -> i32 {
        // EnumDisplayMonitors calls synchronously with a valid rectangle and our stack context.
        let (query, rect) = unsafe { (&mut *(data as *mut Geometry), *rect) };
        query.desktop.left = query.desktop.left.min(rect.left);
        query.desktop.top = query.desktop.top.min(rect.top);
        query.desktop.right = query.desktop.right.max(rect.right);
        query.desktop.bottom = query.desktop.bottom.max(rect.bottom);
        if query.selected.is_none() {
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) } == 0 {
                return 0;
            }
            if info
                .szDevice
                .iter()
                .copied()
                .take_while(|v| *v != 0)
                .eq(query.id.encode_utf16())
            {
                query.selected = Some(rect);
            }
        }
        1
    }
    let mut query = Geometry {
        id,
        selected: None,
        desktop: RECT {
            left: i32::MAX,
            top: i32::MAX,
            right: i32::MIN,
            bottom: i32::MIN,
        },
    };
    // The client may run headless on a Tokio thread with a DPI-unaware default.
    // Match the physical pixels used by the capture pipeline and restore the caller.
    let enumerated = unsafe {
        let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        ensure!(
            !previous.is_null(),
            "physical display coordinates unavailable"
        );
        let result = EnumDisplayMonitors(
            ptr::null_mut(),
            ptr::null(),
            Some(visit),
            &mut query as *mut _ as isize,
        );
        SetThreadDpiAwarenessContext(previous);
        result
    };
    ensure!(enumerated != 0, "monitor enumeration failed");
    let selected = query.selected.context("monitor no longer active")?;
    let desktop = query.desktop;
    Ok((
        absolute_axis(
            x,
            selected.left,
            (i64::from(selected.right) - i64::from(selected.left)).try_into()?,
            desktop.left.into(),
            desktop.right.into(),
        )?,
        absolute_axis(
            y,
            selected.top,
            (i64::from(selected.bottom) - i64::from(selected.top)).try_into()?,
            desktop.top.into(),
            desktop.bottom.into(),
        )?,
    ))
}

/// Held presses belong to exactly one authorized controller. Retry blocked releases on desktop return.
pub struct InputState {
    keys: BTreeSet<(u16, bool)>,
    buttons: BTreeSet<String>,
    pending_release: bool,
    inject: fn(INPUT) -> Result<()>,
}

impl Default for InputState {
    fn default() -> Self {
        Self {
            keys: BTreeSet::new(),
            buttons: BTreeSet::new(),
            pending_release: false,
            inject: submit,
        }
    }
}

impl InputState {
    fn inject_transition(&mut self, event: INPUT, down: bool) -> Result<()> {
        let result = (self.inject)(event);
        if !down && result.is_err() {
            self.defer_release_all();
        }
        result
    }

    pub fn key(&mut self, vk: u16, down: bool) -> Result<()> {
        let extended =
            matches!(vk,0x21..=0x28 | 0x2c..=0x2e | 0x5b..=0x5d | 0x6f | 0x90 | 0xa3 | 0xa5);
        self.key_extended(vk, down, extended)
    }

    /// Accept explicit E0 metadata to distinguish keypad Enter from the main Return key.
    pub fn key_extended(&mut self, vk: u16, down: bool, extended: bool) -> Result<()> {
        ensure!(!self.pending_release || !down, "pending input release");
        ensure!((8..=254).contains(&vk), "unsupported Windows virtual key");
        if !down && !self.keys.contains(&(vk, extended)) {
            return Ok(());
        }
        self.inject_transition(key_input(vk, down, extended), down)?;
        if down {
            self.keys.insert((vk, extended));
        } else {
            self.keys.remove(&(vk, extended));
        }
        Ok(())
    }

    pub fn pointer(&mut self, id: &str, x: f64, y: f64) -> Result<()> {
        ensure!(!self.pending_release, "pending input release");
        let (dx, dy) = absolute_point(id, x, y)?;
        (self.inject)(mouse_input(
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
            dx,
            dy,
            0,
        ))
    }

    pub fn button(&mut self, name: &str, down: bool) -> Result<()> {
        ensure!(!self.pending_release || !down, "pending input release");
        let (flags, data) = button_flags(name, down)?;
        if down == self.buttons.contains(name) {
            return Ok(());
        }
        self.inject_transition(mouse_input(flags, 0, 0, data), down)?;
        if down {
            self.buttons.insert(name.to_owned());
        } else {
            self.buttons.remove(name);
        }
        Ok(())
    }

    /// Deltas use Windows wheel units (120 per detent), with positive values up/right.
    pub fn wheel(&mut self, dx: i32, dy: i32) -> Result<()> {
        ensure!(!self.pending_release, "pending input release");
        if dx != 0 {
            (self.inject)(mouse_input(MOUSEEVENTF_HWHEEL, 0, 0, dx as u32))?;
        }
        if dy != 0 {
            (self.inject)(mouse_input(MOUSEEVENTF_WHEEL, 0, 0, dy as u32))?;
        }
        Ok(())
    }

    /// An early desktop or authorization check rejected a release. Only inputs
    /// already pressed by this controller need cleanup when injection is safe.
    pub fn defer_release_all(&mut self) {
        self.pending_release = !self.keys.is_empty() || !self.buttons.is_empty();
    }

    /// Retry only releases blocked during a secure desktop or integrity transition.
    pub fn retry_release(&mut self) -> Result<()> {
        if self.pending_release {
            self.release_all()?;
        }
        Ok(())
    }

    pub fn release_all(&mut self) -> Result<()> {
        let mut last = None;
        for (key, extended) in self.keys.clone() {
            if let Err(e) = self.key_extended(key, false, extended) {
                last = Some(e);
            }
        }
        for button in self.buttons.clone() {
            if let Err(e) = self.button(&button, false) {
                last = Some(e);
            }
        }
        self.pending_release = last.is_some();
        last.map_or(Ok(()), Err)
    }
}

const MAX_CLIPBOARD_UTF8: usize = 1024 * 1024;

fn read_native_clipboard(check: impl FnOnce() -> Result<()>) -> Result<String> {
    use clipboard_win::{
        Clipboard,
        formats::{CF_UNICODETEXT, Unicode},
        raw,
    };
    let _clipboard =
        Clipboard::new_attempts(10).map_err(|e| anyhow::anyhow!("open clipboard: {e}"))?;
    check()?;
    let size = raw::size(CF_UNICODETEXT)
        .ok_or_else(|| anyhow::anyhow!("no Unicode text on clipboard"))?
        .get();
    ensure!(
        size <= 2 * MAX_CLIPBOARD_UTF8 + 16,
        "clipboard text exceeds transfer limit"
    );
    let text: String =
        clipboard_win::get(Unicode).map_err(|e| anyhow::anyhow!("read Unicode clipboard: {e}"))?;
    ensure!(
        text.len() <= MAX_CLIPBOARD_UTF8,
        "clipboard text exceeds transfer limit"
    );
    Ok(text)
}

fn write_native_clipboard(value: &str, check: impl FnOnce() -> Result<()>) -> Result<()> {
    use clipboard_win::{Clipboard, formats::Unicode};
    use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
    ensure!(
        value.len() <= MAX_CLIPBOARD_UTF8 && !value.contains('\0'),
        "invalid Windows clipboard text size or embedded NUL"
    );
    // EmptyClipboard and SetClipboardData require an owned HWND. Supply a message-only window,
    // so this works equally in headless sessions and on a GPUI worker thread.
    struct Window(HWND);
    impl Drop for Window {
        fn drop(&mut self) {
            unsafe {
                DestroyWindow(self.0);
            }
        }
    }
    let window = unsafe {
        CreateWindowExW(
            0,
            windows_sys::core::w!("STATIC"),
            std::ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    ensure!(
        !window.is_null(),
        "cannot create clipboard owner window: {}",
        std::io::Error::last_os_error()
    );
    let owner = Window(window);
    let _clipboard = Clipboard::new_attempts_for(owner.0.cast(), 10)
        .map_err(|e| anyhow::anyhow!("open clipboard: {e}"))?;
    check()?;
    clipboard_win::set(Unicode, value).map_err(|e| anyhow::anyhow!("write Unicode clipboard: {e}"))
}

pub fn clipboard_get() -> Result<String> {
    allowed()?;
    read_native_clipboard(allowed)
}

pub fn clipboard_set(value: &str) -> Result<()> {
    allowed()?;
    write_native_clipboard(value, allowed)
}
#[cfg(test)]
mod pointer_bench;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_input_encodes_extended_keys_and_all_five_mouse_buttons() {
        for (vk, extended, scan) in [
            (VK_F8, false, 0x42),
            (VK_RETURN, false, 0x1c),
            (VK_RETURN, true, 0x1c),
            (VK_LSHIFT, false, 0x2a),
            (VK_RSHIFT, false, 0x36),
            (VK_LCONTROL, false, 0x1d),
            (VK_RCONTROL, true, 0x1d),
            (VK_LMENU, false, 0x38),
            (VK_RMENU, true, 0x38),
            (VK_PAUSE, false, 0),
            (VK_PACKET, false, 0),
        ] {
            for down in [true, false] {
                let input = key_input(vk, down, extended);
                assert_eq!(input.r#type, INPUT_KEYBOARD);
                let key = unsafe { input.Anonymous.ki };
                assert_eq!(key.wVk, vk);
                assert_eq!(key.wScan, scan);
                assert_eq!(key.dwFlags & (KEYEVENTF_SCANCODE | KEYEVENTF_UNICODE), 0);
                assert_eq!(key.dwFlags & KEYEVENTF_EXTENDEDKEY != 0, extended);
                assert_eq!(key.dwFlags & KEYEVENTF_KEYUP != 0, !down);
            }
        }
        for (name, down, up, data) in [
            ("left", MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
            ("right", MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
            ("middle", MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
            ("back", MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 1),
            ("forward", MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, 2),
        ] {
            assert_eq!(button_flags(name, true).unwrap(), (down, data));
            assert_eq!(button_flags(name, false).unwrap(), (up, data));
        }
        assert!(button_flags("unknown", true).is_err());
    }

    #[test]
    fn pending_release_blocks_new_inputs_until_cleanup() {
        let mut input = InputState {
            pending_release: true,
            ..Default::default()
        };
        assert!(input.key(VK_F24, true).is_err());
        assert!(input.button("left", true).is_err());
        assert!(input.pointer("fixture", 0., 0.).is_err());
        assert!(input.wheel(1, 0).is_err());
        input.retry_release().unwrap();
        assert!(!input.pending_release);
    }

    #[test]
    fn failed_ups_block_drag_until_owned_inputs_are_released() {
        for release_button in [true, false] {
            let mut input = InputState {
                inject: |_| Ok(()),
                ..Default::default()
            };
            input.key_extended(VK_LCONTROL, true, false).unwrap();
            input.button("left", true).unwrap();
            input.inject = |_| bail!("fixture refused injection");
            let rejected = if release_button {
                input.button("left", false)
            } else {
                input.key_extended(VK_LCONTROL, false, false)
            };
            assert!(rejected.is_err());
            assert!(
                input.pending_release,
                "the rejected up must schedule cleanup"
            );
            assert!(
                input
                    .pointer("fixture", 0.25, 0.75)
                    .unwrap_err()
                    .to_string()
                    .contains("pending")
            );
            assert!(
                input
                    .button("right", true)
                    .unwrap_err()
                    .to_string()
                    .contains("pending")
            );
            input.inject = |evt| {
                if evt.r#type == INPUT_MOUSE {
                    bail!("fixture still refuses mouse up");
                }
                assert_eq!(unsafe { evt.Anonymous.ki }.dwFlags, KEYEVENTF_KEYUP);
                Ok(())
            };
            assert!(input.retry_release().is_err());
            assert!(input.keys.is_empty());
            assert!(input.buttons.contains("left") && input.pending_release);
            input.inject = |evt| {
                assert_eq!(evt.r#type, INPUT_MOUSE);
                assert_eq!(unsafe { evt.Anonymous.mi }.dwFlags, MOUSEEVENTF_LEFTUP);
                Ok(())
            };
            input.retry_release().unwrap();
            assert!(input.buttons.is_empty() && !input.pending_release);
            input.inject = |_| panic!("successful releases must not be repeated");
            input.retry_release().unwrap();
        }
    }

    #[test]
    fn rejected_down_and_unknown_up_create_no_pending_release() {
        let mut input = InputState {
            inject: |_| bail!("fixture refused injection"),
            ..Default::default()
        };
        assert!(input.button("left", true).is_err());
        assert!(input.key(VK_F8, true).is_err());
        input.inject = |_| panic!("unowned releases must not reach the desktop");
        input.key(VK_F8, false).unwrap();
        input.button("left", false).unwrap();
        input.defer_release_all();
        input.retry_release().unwrap();
        assert!(input.keys.is_empty() && input.buttons.is_empty() && !input.pending_release);
    }

    #[test]
    fn release_rejected_before_injection_can_be_deferred_without_os_io() {
        let mut input = InputState {
            inject: |_| Ok(()),
            ..Default::default()
        };
        input.button("left", true).unwrap();
        input.inject = |_| panic!("the release must be deferred while the desktop is protected");
        input.defer_release_all();
        assert!(input.pending_release && input.buttons.contains("left"));
        input.inject = |event| {
            assert_eq!(event.r#type, INPUT_MOUSE);
            assert_eq!(unsafe { event.Anonymous.mi }.dwFlags, MOUSEEVENTF_LEFTUP);
            Ok(())
        };
        input.retry_release().unwrap();
        assert!(input.buttons.is_empty() && !input.pending_release);
    }

    #[test]
    fn pointer_maps_negative_origins_and_single_pixels() {
        let samples = [
            (-1280, 1280, 0.),
            (-1280, 1280, 1.),
            (0, 1920, 0.5),
            (0, 1920, 1.),
        ];
        for (origin, span, v) in samples {
            let a = absolute_axis(v, origin, span, -1280, 1920).unwrap();
            let pixel = i64::from(a) * 3200 / 65536 - 1280;
            assert_eq!(
                pixel,
                i64::from(origin) + (v * f64::from(span - 1)).round() as i64
            );
        }
        assert_eq!(absolute_axis(1., 2, 1, 2, 3).unwrap(), 0);
        assert!(absolute_axis(f64::NAN, 0, 100, 0, 100).is_err());
    }
}

#[cfg(test)]
mod isolated_clipboard {
    use super::*;
    use std::{process::Command, ptr};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CWF_CREATE_ONLY, WINSTA_READATTRIBUTES, WSF_VISIBLE,
    };
    use windows_sys::Win32::{Foundation::GENERIC_ALL, System::StationsAndDesktops::*};

    fn station_info(station: HWINSTA) -> (String, bool) {
        let mut name = [0u16; 260];
        let mut flags = USEROBJECTFLAGS::default();
        let mut bytes = 0;
        unsafe {
            assert_ne!(
                GetUserObjectInformationW(
                    station,
                    UOI_NAME,
                    name.as_mut_ptr().cast(),
                    size_of_val(&name) as u32,
                    &mut bytes
                ),
                0
            );
            assert_ne!(
                GetUserObjectInformationW(
                    station,
                    UOI_FLAGS,
                    (&mut flags as *mut USEROBJECTFLAGS).cast(),
                    size_of_val(&flags) as u32,
                    &mut bytes
                ),
                0
            );
        }
        (
            crate::read_wide(&name),
            flags.dwFlags & WSF_VISIBLE as u32 != 0,
        )
    }

    #[test]
    #[ignore = "requires a disposable Windows test machine that allows exclusive station creation"]
    fn native_unicode_in_private_station() {
        const FLAG: &str = "DESK_TEST_PRIVATE_CLIPBOARD_STATION";
        if std::env::var_os(FLAG).is_none() {
            let child = Command::new(std::env::current_exe().unwrap())
                .env(FLAG, "child")
                .args([
                    "--exact",
                    "input::isolated_clipboard::native_unicode_in_private_station",
                    "--nocapture",
                    "--include-ignored",
                ])
                .output()
                .unwrap();
            assert!(
                child.status.success(),
                "{} {}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            print!("{}", String::from_utf8_lossy(&child.stdout));
            return;
        }
        let name = format!("DeskClipTest-{}", uuid::Uuid::new_v4());
        let private_name = unsafe {
            let original = GetProcessWindowStation();
            let (original_name, _) = station_info(original);
            let mut station = CreateWindowStationW(
                crate::wide(&name).as_ptr(),
                CWF_CREATE_ONLY,
                GENERIC_ALL,
                ptr::null(),
            );
            if station.is_null() {
                let named_error = std::io::Error::last_os_error();
                // NULL requests a name derived from the logon session. CREATE_ONLY proves freshness.
                station =
                    CreateWindowStationW(ptr::null(), CWF_CREATE_ONLY, GENERIC_ALL, ptr::null());
                if station.is_null() {
                    let generated_error = std::io::Error::last_os_error();
                    let existing = CreateWindowStationW(
                        ptr::null(),
                        0,
                        WINSTA_READATTRIBUTES as u32,
                        ptr::null(),
                    );
                    let existing_info = if existing.is_null() {
                        format!(
                            "read attributes failed: {}",
                            std::io::Error::last_os_error()
                        )
                    } else {
                        let (n, visible) = station_info(existing);
                        CloseWindowStation(existing);
                        format!("{n}, visible={visible}")
                    };
                    panic!(
                        "private clipboard unavailable; named create: {named_error}; system-named create: {generated_error}; read-only station: {existing_info}; original: {original_name}"
                    );
                }
            } else {
                assert_eq!(station_info(station).0, name);
            }
            let (private, visible) = station_info(station);
            assert_ne!(station, original);
            assert!(!private.is_empty() && !private.eq_ignore_ascii_case(&original_name));
            assert!(!private.eq_ignore_ascii_case("WinSta0") && !visible);
            assert_ne!(SetProcessWindowStation(station), 0);
            let desk = CreateDesktopW(
                windows_sys::core::w!("Fixture"),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                GENERIC_ALL,
                ptr::null(),
            );
            assert!(!desk.is_null());
            assert_ne!(SetThreadDesktop(desk), 0);
            private
        };
        let confirm = || {
            let (current, visible) = station_info(unsafe { GetProcessWindowStation() });
            ensure!(
                current == private_name && !visible,
                "fixture lost private station"
            );
            Ok(())
        };
        confirm().unwrap();
        for text in ["中文剪贴板\r\n第二行🙂", "", "repeat"] {
            write_native_clipboard(text, confirm).unwrap();
            assert_eq!(read_native_clipboard(confirm).unwrap(), text);
        }
        assert!(write_native_clipboard("embedded\0NUL", confirm).is_err());
        println!(
            "DELIVERED: native Unicode clipboard on an exclusively created, noninteractive station"
        );
    }
}
#[cfg(test)]
mod focus_probe {
    use super::*;
    use std::{
        ptr, thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    #[test]
    #[ignore = "manual dedicated Windows desktop; click the fixture window to opt in"]
    fn owned_window_key_delivery() {
        if !interactive_desktop() {
            println!("SKIPPED: the console desktop is locked or unavailable");
            return;
        }
        unsafe {
            let window = CreateWindowExW(
                0,
                windows_sys::core::w!("STATIC"),
                windows_sys::core::w!("DeskStream input check - click this test window"),
                WS_OVERLAPPEDWINDOW,
                100,
                100,
                520,
                160,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            );
            assert!(!window.is_null());
            // No SetForegroundWindow, hotkey, focus stealing, or interaction with other windows.
            ShowWindow(window, SW_SHOWNOACTIVATE);
            let stop = Instant::now() + Duration::from_secs(8);
            let mut msg = MSG::default();
            let mut clicked = false;
            while Instant::now() < stop && !(clicked && GetForegroundWindow() == window) {
                while PeekMessageW(&mut msg, window, 0, 0, PM_REMOVE) != 0 {
                    clicked |= matches!(msg.message, WM_LBUTTONDOWN | WM_NCLBUTTONDOWN);
                    DispatchMessageW(&msg);
                }
                thread::sleep(Duration::from_millis(20));
            }
            if !clicked || !interactive_desktop() || GetForegroundWindow() != window {
                DestroyWindow(window);
                println!("SKIPPED: fixture did not own foreground");
                return;
            }
            let events = [
                key_input(VK_F24, true, false),
                key_input(VK_F24, false, false),
            ];
            // Send a single batch of a non-printing key. The foreground test is immediately before SendInput.
            if GetFocus() != window || GetForegroundWindow() != window {
                DestroyWindow(window);
                println!("SKIPPED: fixture lost keyboard focus");
                return;
            }
            assert_eq!(SendInput(2, events.as_ptr(), size_of::<INPUT>() as i32), 2);
            let mut keys = Vec::new();
            let stop = Instant::now() + Duration::from_secs(2);
            while Instant::now() < stop && keys.len() < 2 {
                while PeekMessageW(&mut msg, window, 0, 0, PM_REMOVE) != 0 {
                    if msg.hwnd == window
                        && msg.wParam == usize::from(VK_F24)
                        && matches!(msg.message, WM_KEYDOWN | WM_KEYUP)
                    {
                        keys.push(msg.message);
                    }
                    DispatchMessageW(&msg);
                }
                thread::sleep(Duration::from_millis(5));
            }
            DestroyWindow(window);
            assert_eq!(keys, [WM_KEYDOWN, WM_KEYUP]);
            println!("DELIVERED: fixture received VK_F24 down/up");
        }
    }
}
