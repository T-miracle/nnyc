use super::{SessionView, Surface, View, owner, windows};
use gpui_kit::{AnyView, AppContext, application, assets, base, init, px, size};
use std::{
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

fn rect(hwnd: HWND) -> [i32; 4] {
    let mut r = RECT::default();
    assert_ne!(unsafe { GetWindowRect(hwnd, &mut r) }, 0);
    [r.left, r.top, r.right, r.bottom]
}

/// Dispatch to the test surface only. SetKeyboardState is scoped to this GUI thread.
fn chord(surface: HWND) {
    unsafe {
        let mut saved = [0u8; 256];
        assert_ne!(GetKeyboardState(saved.as_mut_ptr()), 0);
        let mut chord = saved;
        chord[VK_CONTROL as usize] = 0x80;
        chord[VK_MENU as usize] = 0x80;
        assert_ne!(SetKeyboardState(chord.as_ptr()), 0);
        SendMessageW(surface, WM_SYSKEYDOWN, b'F'.into(), 1);
        SendMessageW(surface, WM_SYSKEYUP, b'F'.into(), 1);
        assert_ne!(SetKeyboardState(saved.as_ptr()), 0);
    }
}

#[test]
#[ignore = "opens a real Windows session window and checks physical monitor coordinates"]
fn session_fullscreen_covers_monitor_and_restores_bounds() {
    let result = Arc::new(Mutex::new(None));
    let stored = result.clone();
    application().with_assets(assets::Assets).run(move |cx| {
        init(cx);
        let (tx, _commands) = tokio::sync::mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(View {
            peer: "test".into(),
            session: "test".into(),
            channel: true,
            control_ready: true,
            width: 1280,
            height: 720,
            ..Default::default()
        }));
        let options = windows::options("DeskStream · 全屏验收", size(px(820.), px(540.)), cx);
        let mut handles = (0, 0);
        let test_window = cx.open_window(options, |window, app| {
            let hwnd = owner(window);
            let surface = Rc::new(Surface::new(hwnd, tx.clone()).unwrap());
            handles = (hwnd as usize, surface.hwnd as usize);
            let panel: AnyView = app
                .new(|cx| SessionView::new(surface, state, tx, "test".into(), false, window, cx))
                .into();
            app.new(|cx| base::Root::new(panel, window, cx))
        }).unwrap();
        cx.spawn(async move |cx| {
            let wait = |ms| cx.background_executor().timer(Duration::from_millis(ms));
            wait(600).await;
            let (parent, video) = (handles.0 as HWND, handles.1 as HWND);
            let original = rect(parent);
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            assert_ne!(unsafe {
                GetMonitorInfoW(MonitorFromWindow(parent, MONITOR_DEFAULTTONEAREST), &mut info)
            }, 0);
            let r = info.rcMonitor;
            let monitor = [r.left, r.top, r.right, r.bottom];
            chord(video);
            wait(600).await;
            let fullscreen = rect(parent);
            let canvas = rect(video);
            chord(video);
            wait(600).await;
            let restored = rect(parent);
            println!("window={original:?} monitor={monitor:?} fullscreen={fullscreen:?} canvas={canvas:?} restored={restored:?}");
            *stored.lock().unwrap() = Some(
                original != monitor && fullscreen == monitor && canvas == monitor && original == restored,
            );
            test_window.update(cx, |_, window, _| window.remove_window()).unwrap();
            cx.background_executor().timer(Duration::from_millis(200)).await;
            cx.update(|app| app.quit());
        }).detach();
    });
    assert_eq!(*result.lock().unwrap(), Some(true));
}
