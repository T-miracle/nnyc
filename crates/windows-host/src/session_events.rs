//! Windows sends WTS notifications to a window in the enrolled user's session.
//! Events request a fresh desktop-state query. Their payload alone never enables I/O.
use std::{
    io, ptr,
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc},
    thread,
};
use windows_sys::Win32::{
    Foundation::{ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        RemoteDesktop::{
            NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification,
            WTSUnRegisterSessionNotification,
        },
        Threading::GetCurrentThreadId,
    },
    UI::WindowsAndMessaging::*,
};

const RECHECK: u32 = WM_APP + 1;

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_WTSSESSION_CHANGE {
            PostMessageW(hwnd, RECHECK, w, 0);
            return 0;
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}

fn register_window() -> io::Result<HWND> {
    unsafe {
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: GetModuleHandleW(ptr::null()),
            lpszClassName: windows_sys::w!("DeskStream.ConsoleNotifications"),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
            return Err(io::Error::last_os_error());
        }
        let hwnd = CreateWindowExW(
            0,
            class.lpszClassName,
            ptr::null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            ptr::null_mut(),
            class.hInstance,
            ptr::null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
        if WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) == 0 {
            let err = io::Error::last_os_error();
            DestroyWindow(hwnd);
            return Err(err);
        }
        Ok(hwnd)
    }
}

/// Keeps a message-only window alive for GUI and background hosts alike.
pub struct ConsoleNotifications {
    thread_id: u32,
    worker: Option<thread::JoinHandle<()>>,
    saw_lock: Arc<AtomicBool>,
}

impl ConsoleNotifications {
    /// Preserve a lock edge even if a subsequent unlock coalesces with the wakeup.
    pub fn take_lock_notice(&self) -> bool {
        self.saw_lock.swap(false, Ordering::AcqRel)
    }

    /// Probe the same Windows subscription used by a host, without locking or waking a screen.
    pub fn diagnose() -> io::Result<String> {
        let _subscription = Self::subscribe(|| {})?;
        let state = match crate::desktop_state() {
            crate::DesktopState::Interactive => "桌面已解锁",
            crate::DesktopState::Locked => "桌面已锁定",
            crate::DesktopState::SignIn => "等待 Windows 首次登录",
            crate::DesktopState::SecureDesktop => "Windows 安全桌面",
            crate::DesktopState::InactiveSession => "当前用户未连接实体控制台",
            crate::DesktopState::ProtectedOrUnavailable => "Windows 正在保护或切换桌面",
        };
        Ok(format!("Windows 会话通知已就绪，{state}"))
    }

    pub fn subscribe(on_change: impl Fn() + Send + 'static) -> io::Result<Self> {
        let (ready, started) = mpsc::sync_channel(1);
        let saw_lock = Arc::new(AtomicBool::new(false));
        let worker_lock = Arc::clone(&saw_lock);
        let worker = thread::Builder::new()
            .name("windows-session-events".into())
            .spawn(move || {
                let hwnd = match register_window() {
                    Ok(hwnd) => hwnd,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                unsafe {
                    if ready.send(Ok(GetCurrentThreadId())).is_ok() {
                        let mut msg = MSG::default();
                        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
                            if msg.hwnd == hwnd && msg.message == RECHECK {
                                if msg.wParam == WTS_SESSION_LOCK as usize {
                                    worker_lock.store(true, Ordering::Release);
                                }
                                on_change();
                            } else {
                                DispatchMessageW(&msg);
                            }
                        }
                    }
                    WTSUnRegisterSessionNotification(hwnd);
                    DestroyWindow(hwnd);
                }
            })?;
        let thread_id = started.recv().map_err(io::Error::other)??;
        Ok(Self {
            thread_id,
            worker: Some(worker),
            saw_lock,
        })
    }
}

impl Drop for ConsoleNotifications {
    fn drop(&mut self) {
        unsafe {
            PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires an interactive Windows session with WTS running"]
    fn session_message_wakes_only_the_subscribed_worker() {
        let (notify, signal) = mpsc::channel();
        let watcher = ConsoleNotifications::subscribe(move || {
            let _ = notify.send(());
        })
        .unwrap();
        // Deliver a notification to our own message-only window. The physical desktop stays as it is.
        let mut window = ptr::null_mut();
        unsafe {
            loop {
                window = FindWindowExW(
                    HWND_MESSAGE,
                    window,
                    windows_sys::w!("DeskStream.ConsoleNotifications"),
                    ptr::null(),
                );
                assert!(
                    !window.is_null(),
                    "the worker's notification window was not found"
                );
                if GetWindowThreadProcessId(window, ptr::null_mut()) == watcher.thread_id {
                    break;
                }
            }
            assert_ne!(
                PostMessageW(window, WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK as usize, 0),
                0
            );
            assert_ne!(
                PostMessageW(window, WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK as usize, 0),
                0
            );
        }
        for _ in 0..2 {
            signal.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
        }
        assert!(watcher.take_lock_notice());
        assert!(!watcher.take_lock_notice());
        drop(watcher);
        assert!(signal.recv().is_err());
    }
}
