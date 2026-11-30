use crate::{
    lock_console::Input,
    runtime::{Command, View},
};
use gpui_kit::{
    prelude::FluentBuilder,
    component::{
        Disableable,
        button::{Button, ButtonVariants},
    },
    *,
};
use std::{cell::Cell, rc::Rc, sync::Arc};
use tokio::sync::mpsc::UnboundedSender;

/// Use the system's pictured credential UI for every interaction. No DeskStream
/// text field or clipboard ever contains a composed Windows password.
pub(super) struct LockPanel {
    focus: FocusHandle,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    image: Option<Arc<RenderImage>>,
    painted: Rc<Cell<u64>>,
}
impl LockPanel {
    pub fn new(focus: FocusHandle) -> Self {
        Self {
            focus,
            bounds: Default::default(),
            image: None,
            painted: Default::default(),
        }
    }
    pub fn clear(&mut self, cx: &mut App, window: Option<&mut Window>) {
        if let Some(image) = self.image.take() {
            cx.drop_image(image, window);
        }
        self.bounds.set(None);
        self.painted.set(0);
    }
    /// Hold the last login picture without its keyboard, pointer or paint acknowledgements.
    pub fn last_picture(&self) -> AnyElement {
        div().size_full().when_some(self.image.clone(), |panel, image| {
            panel.child(img(image).size_full().object_fit(ObjectFit::Contain))
        }).into_any_element()
    }
    /// Display the last authenticated frame during process handoff, with no input handlers.
    pub fn handoff_picture(&mut self, image: Arc<RenderImage>, window: &mut Window, cx: &mut App) -> AnyElement {
        if self.image.as_ref().is_none_or(|old| !Arc::ptr_eq(old, &image)) {
            self.clear(cx, Some(window));
            self.image = Some(image);
        }
        self.last_picture()
    }
    pub fn render(
        &mut self,
        view: &View,
        tx: &UnboundedSender<Command>,
        enabled: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        if let (Some(epoch), Some(frame)) = (view.lock_epoch, &view.lock_picture) {
            if self
                .image
                .as_ref()
                .is_none_or(|old| !Arc::ptr_eq(old, &frame.image))
            {
                let first = self.image.is_none();
                self.clear(cx, Some(window));
                self.image = Some(frame.image.clone());
                if first && enabled {
                    self.focus.focus(window, cx);
                }
            }
            let image = frame.image.clone();
            let serial = frame.serial;
            let layout_id = frame.geometry.map(|g| g.id);
            let painted = self.painted.clone();
            let confirmation = tx.clone();
            let layout = self.bounds.clone();
            let hit = self.bounds.clone();
            let focus = self.focus.clone();
            let keys = tx.clone();
            let mouse = tx.clone();
            let dimensions = (f64::from(frame.width), f64::from(frame.height));
            return div()
                .id("windows-console-picture")
                .track_focus(&self.focus)
                .relative()
                .size_full()
                .child(
                    img(image)
                        .absolute()
                        .inset_0()
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
                .child(
                    canvas(
                        move |bounds, _, _| layout.set(Some(bounds)),
                        move |_, _, _, _| {
                            if painted.replace(serial) != serial {
                                let _ = confirmation.send(Command::LockPresented { epoch, serial });
                            }
                        },
                    )
                    .size_full(),
                )
                .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                    if !enabled {
                        return;
                    }
                    focus.focus(window, cx);
                    if let Some(bounds) = hit.get() {
                        let n = |p: Pixels| f64::from(f32::from(p));
                        let point = crate::surface::fitted_point(
                            n(event.position.x - bounds.origin.x),
                            n(event.position.y - bounds.origin.y),
                            (n(bounds.size.width), n(bounds.size.height)),
                            dimensions,
                            false,
                        );
                        if let Some((x, y)) = point {
                            let coord = |val: f64| (val.clamp(0., 1.) * 65535.).round() as u16;
                            let _ = mouse.send(Command::LockInput {
                                epoch,
                                layout_id,
                                input: Input::Click {
                                    x: coord(x),
                                    y: coord(y),
                                },
                            });
                        }
                    }
                    cx.stop_propagation();
                })
                .on_key_down(move |event, _, cx| {
                    if enabled {
                        if let Some(symbol) = keysym(&event.keystroke) {
                            let _ = keys.send(Command::LockInput {
                                epoch,
                                layout_id,
                                input: Input::Key { symbol },
                            });
                        }
                        cx.stop_propagation();
                    }
                })
                .into_any_element();
        }
        self.clear(cx, Some(window));
        if view.lock_opening || view.lock_message.is_empty() {
            return div().size_full().into_any_element();
        }
        // Only a reported capture failure gets a recovery action. Normal lock
        // and unlock handoffs have no DeskStream interstitial.
        let mut panel = div().size_full().flex().flex_col().justify_end()
            .items_start().p_3().gap_2().text_color(rgb(0xd4dee8))
            .child(view.lock_message.clone());
        if let Some(epoch) = view.lock_epoch.filter(|_| !view.lock_opening) {
            let send = tx.clone();
            panel = panel.child(
                Button::new("open-lock-console")
                    .primary()
                    .label("重新打开 Windows 登录页")
                    .disabled(!enabled)
                    .on_click(move |_, _, _| {
                        let _ = send.send(Command::OpenLockConsole { epoch });
                    }),
            );
        }
        panel.into_any_element()
    }
}

fn keysym(key: &Keystroke) -> Option<u32> {
    if key.modifiers.platform || key.modifiers.function {
        return None;
    }
    // AltGr keyboards may supply an actual printable character with Ctrl+Alt held.
    if (key.modifiers.control || key.modifiers.alt)
        && !(key.modifiers.control && key.modifiers.alt && key.key_char.is_some())
    {
        return None;
    }
    let named = match key.key.as_str() {
        "backspace" => 0xff08,
        "tab" => 0xff09,
        "enter" | "return" => 0xff0d,
        "escape" => 0xff1b,
        "home" => 0xff50,
        "left" => 0xff51,
        "up" => 0xff52,
        "right" => 0xff53,
        "down" => 0xff54,
        "end" => 0xff57,
        "delete" => 0xffff,
        "space" => 0x20,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    let mut chars = key.key_char.as_deref().unwrap_or(&key.key).chars();
    let c = chars.next()?;
    if chars.next().is_some() || c.is_control() {
        return None;
    }
    Some(if c as u32 <= 255 {
        c as u32
    } else {
        0x01000000 | c as u32
    })
}
