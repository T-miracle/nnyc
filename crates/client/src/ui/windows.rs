use super::{Desk, SessionView, Surface, owner};
use crate::runtime::{Command, View};
use gpui_kit::*;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc::UnboundedSender;

const CAPTION_BUTTON_WIDTH: f32 = 36.;
pub(super) const CAPTION_CONTROLS_WIDTH: f32 = CAPTION_BUTTON_WIDTH * 3.;

struct ViewerWindow {
    handle: AnyWindowHandle,
    content: Entity<SessionView>,
    peer: String,
    ticket: u64,
}

#[derive(Default)]
pub(super) struct ViewerSlot {
    current: RefCell<Option<ViewerWindow>>,
    next_ticket: Cell<u64>,
}

impl ViewerSlot {
    /// The registry outlives the launcher so the remote window can finish a session independently.
    pub(super) fn watch(
        state: Arc<Mutex<View>>,
        tx: UnboundedSender<Command>,
        cx: &mut App,
    ) -> Rc<Self> {
        let slot = Rc::new(Self::default());
        let closed = slot.clone();
        let close_state = state.clone();
        cx.on_window_closed(move |cx, id| {
            let mut current = closed.current.borrow_mut();
            if current.as_ref().is_some_and(|v| v.handle.window_id() == id)
                && let Some(viewer) = current.take()
            {
                let _ = tx.send(Command::CloseViewer {
                    id: viewer.peer,
                    ticket: viewer.ticket,
                });
            }
            drop(current);
            // A host keeps its signaling connection when its launcher is closed.
            // Only an explicit launch request should recreate that window.
            if cx.windows().is_empty() && !close_state.lock().unwrap().allow {
                cx.quit();
            } else {
                cx.refresh_windows();
            }
        })
        .detach();
        let watching = slot.clone();
        cx.spawn(async move |cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(180))
                    .await;
                let handle = {
                    let active = watching.current.borrow();
                    active.as_ref().and_then(|v| {
                        let snapshot = state.lock().unwrap();
                        (snapshot.shutdown
                            || (snapshot.viewer_ticket == v.ticket
                                && snapshot.viewer_target.as_deref() != Some(v.peer.as_str())))
                        .then_some(v.handle)
                    })
                };
                if let Some(handle) = handle {
                    cx.update(|cx| {
                        let _ = handle.update(cx, |_, w, _| w.remove_window());
                    });
                }
            }
        })
        .detach();
        slot
    }
}

pub(super) fn options(title: &str, preferred: Size<Pixels>, cx: &App) -> WindowOptions {
    let bounds = Bounds::centered(None, preferred, cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(640.), px(420.))),
        titlebar: Some(TitlebarOptions {
            title: Some(title.to_owned().into()),
            appears_transparent: true,
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub(super) fn close_viewer_window(w: &mut Window, _: &mut App) {
    w.remove_window();
}

pub(super) fn window_controls() -> Div {
    use gpui_kit::component::button::{Button, ButtonVariants};
    let control = |text: &'static str, name: &'static str, action: fn(&mut Window, &mut App)| {
        Button::new(name)
            .ghost()
            .w(px(CAPTION_BUTTON_WIDTH))
            .h(px(32.))
            .p_0()
            .label(text)
            .accessibility_label(name)
            .on_click(move |_, w, cx| action(w, cx))
    };
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .child(control("─", "最小化窗口", |w, _| {
            w.minimize_window()
        }))
        .child(control("□", "最大化或还原窗口", |w, _| {
            w.zoom_window()
        }))
        .child(control("×", "关闭窗口", close_viewer_window))
}

impl Desk {
    pub(super) fn viewer_target(&self) -> Option<String> {
        self.viewer
            .current
            .borrow()
            .as_ref()
            .map(|v| v.peer.clone())
    }

    pub(super) fn open_viewer(
        &mut self,
        peer: String,
        files: bool,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_error = None;
        if let Some(viewer) = self.viewer.current.borrow().as_ref() {
            if viewer.peer == peer {
                let _ = viewer.handle.update(cx, |_, w, cx| {
                    w.activate_window();
                    if files {
                        viewer.content.update(cx, |s, cx| s.show_files(cx));
                    }
                });
            } else {
                self.open_error = Some("请先结束当前远控，再连接其他设备".into());
            }
            cx.notify();
            return;
        }
        let peer_name = {
            let v = self.state.lock().unwrap();
            if v.host || !v.session.is_empty() || !v.online {
                self.open_error = Some("当前无法发起新连接".into());
                cx.notify();
                return;
            }
            v.devices
                .iter()
                .find(|d| d.id == peer)
                .map(|d| d.name.clone())
                .unwrap_or_else(|| "远程设备".into())
        };
        let options = options(
            &format!("{} · {peer_name} · 远程会话", crate::branding::NAME),
            size(px(1120.), px(720.)),
            cx,
        );
        let tx = self.tx.clone();
        let state = self.state.clone();
        let id = peer.clone();
        let mut built = Err("创建远程画面失败".to_string());
        let window = cx.open_window(options, |w, app| {
            let view: AnyView = match Surface::new(owner(w), tx.clone()) {
                Ok(surface) => {
                    let hwnd = surface.hwnd as usize;
                    let content = app
                        .new(|cx| SessionView::new(Rc::new(surface), state, tx, id, files, w, cx));
                    built = Ok((content.clone(), hwnd));
                    content.into()
                }
                Err(err) => {
                    built = Err(err.to_string());
                    app.new(|_| EmptyView).into()
                }
            };
            app.new(|cx| base::Root::new(view, w, cx))
        });
        match (window, built) {
            (Ok(handle), Ok((content, hwnd))) => {
                let ticket = self.viewer.next_ticket.get().wrapping_add(1);
                self.viewer.next_ticket.set(ticket);
                *self.viewer.current.borrow_mut() = Some(ViewerWindow {
                    handle: handle.into(),
                    content,
                    peer: peer.clone(),
                    ticket,
                });
                if self
                    .tx
                    .send(Command::OpenViewer {
                        id: peer,
                        hwnd,
                        ticket,
                    })
                    .is_err()
                {
                    self.open_error = Some("会话服务已停止".into());
                    let _ = handle.update(cx, |_, w, _| w.remove_window());
                }
            }
            (Ok(handle), Err(message)) => {
                self.open_error = Some(message);
                let _ = handle.update(cx, |_, w, _| w.remove_window());
            }
            (Err(err), _) => self.open_error = Some(format!("打开远程窗口失败：{err}")),
        }
        cx.notify();
    }
}
