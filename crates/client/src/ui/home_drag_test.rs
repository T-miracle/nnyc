use super::{Desk, ViewerSlot, owner, windows};
use crate::{profile::Settings, runtime::View};
use gpui_kit::{AppContext, application, assets, init, point, px, size};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    UI::WindowsAndMessaging::*,
};

fn coordinates(x: i32, y: i32) -> isize {
    ((x as u16 as u32) | ((y as u16 as u32) << 16)) as isize
}

#[test]
#[ignore = "opens an isolated home window and moves it through native Win32 messages"]
fn title_drag_keeps_home_layout_while_windows_moves_it() {
    let observed = Arc::new(Mutex::new(None));
    let result = observed.clone();
    application().with_assets(assets::Assets).run(move |app| {
        init(app);
        let state = Arc::new(Mutex::new(View::default()));
        let (tx, _commands) = tokio::sync::mpsc::unbounded_channel();
        let viewer = ViewerSlot::watch(state.clone(), tx.clone(), app);
        let changes = Rc::new(Cell::new(0));
        let observer = changes.clone();
        let mut hwnd = 0;
        let options =
            windows::options("DeskStream · 主窗口拖动验收", size(px(740.), px(480.)), app);
        let (handle, _home) = gpui_kit::open_window(options, app, |window, app| {
            hwnd = owner(window) as usize;
            app.new(|cx| {
                cx.observe_window_bounds(window, move |_, _, _| observer.set(observer.get() + 1))
                    .detach();
                Desk::make(Settings::default(), viewer, state, tx, window, cx)
            })
        })
        .unwrap();
        app.spawn(async move |cx| {
            cx.background_executor()
                .timer(Duration::from_millis(550))
                .await;
            let hwnd = hwnd as HWND;
            let mut outer = RECT::default();
            let mut client = RECT::default();
            let mut origin = POINT::default();
            unsafe {
                GetWindowRect(hwnd, &mut outer);
                GetClientRect(hwnd, &mut client);
                ClientToScreen(hwnd, &mut origin);
            }
            let scale = handle
                .update(cx, |_, window, _| window.scale_factor())
                .unwrap();
            let y = (24. * scale) as i32;
            let hit = |x, y| unsafe {
                SendMessageW(
                    hwnd,
                    WM_NCHITTEST,
                    0,
                    coordinates(origin.x + x, origin.y + y),
                )
            };
            let hover = |x, y| unsafe {
                SendMessageW(hwnd, WM_MOUSEMOVE, 0, coordinates(x, y));
            };
            hover(90, y * 5);
            let caption = hit(client.right / 2, y);
            hover(client.right / 2, y);
            let button = hit(client.right - y, y);
            let top = hit(client.right / 2, 1);
            let content = hit(client.right / 2, y * 5);
            let before = changes.get();
            unsafe {
                SendMessageW(hwnd, WM_ENTERSIZEMOVE, 0, 0);
            }
            let moved_by = 36;
            for offset in 1..=moved_by {
                let mut next = RECT {
                    left: outer.left + offset,
                    right: outer.right + offset,
                    ..outer
                };
                unsafe {
                    SendMessageW(hwnd, WM_MOVING, 0, &mut next as *mut RECT as isize);
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        next.left,
                        next.top,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            let during = changes.get() - before;
            unsafe {
                SendMessageW(hwnd, WM_EXITSIZEMOVE, 0, 0);
            }
            let after = changes.get() - before;
            let current = handle
                .update(cx, |_, window, _| window.bounds().origin)
                .unwrap();
            let expected = point(
                px((origin.x + moved_by) as f32 / scale),
                px(origin.y as f32 / scale),
            );
            unsafe {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    outer.left,
                    outer.top,
                    outer.right - outer.left + 10,
                    outer.bottom - outer.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            let resize_notified = changes.get() > before + after;
            *result.lock().unwrap() = Some((
                caption,
                button,
                top,
                content,
                during,
                after,
                current == expected,
                resize_notified,
            ));
            handle
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
            cx.update(|app| app.quit());
        })
        .detach();
    });
    let (caption, button, top, content, during, after, synced, resized) =
        observed.lock().unwrap().unwrap();
    eprintln!(
        "hit=[{caption},{button},{top},{content}] bounds updates: during={during}, after release={after}, final position={synced}, resize={resized}"
    );
    assert!(
        during <= 1 && (1..=2).contains(&after),
        "moving across one display relaid out the home window {during} times"
    );
    assert!(synced && resized);
    assert_eq!(
        [caption, button, top, content],
        [
            HTCAPTION as isize,
            HTCLIENT as isize,
            HTTOP as isize,
            HTCLIENT as isize
        ]
    );
}
