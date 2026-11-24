use crate::{
    keyboard::keyboard,
    profile::Settings,
    runtime::{Command, View},
    surface::{Surface, pick_file},
};
use gpui_kit::{
    component::button::{Button, ButtonVariants},
    component::input::{Input, InputState},
    prelude::FluentBuilder,
    *,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc::UnboundedSender;

fn btn(
    label: impl Into<SharedString>,
    primary: bool,
    click: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let label = label.into();
    let button = Button::new(label.clone())
        .accessibility_label(label.clone())
        .label(label);
    (if primary { button.primary() } else { button }).on_click(move |_, w, c| click(w, c))
}
fn label(text: impl Into<SharedString>) -> Div {
    div()
        .text_xs()
        .text_color(rgb(0x546971))
        .child(gpui_kit::component::label::Label::new(text))
}
fn row() -> Div {
    div().flex().items_center().gap_2().flex_wrap()
}
fn panel() -> Div {
    div()
        .flex()
        .flex_col()
        .p_4()
        .gap_3()
        .bg(rgb(0xffffff))
        .border_1()
        .border_color(rgb(0xd8e2e2))
        .rounded_lg()
}
fn field(caption: &'static str, input: &Entity<InputState>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(label(caption))
        .child(Input::new(input).aria_label(caption))
}
fn owner(w: &Window) -> windows_sys::Win32::Foundation::HWND {
    match HasWindowHandle::window_handle(w).ok().map(|h| h.as_raw()) {
        Some(RawWindowHandle::Win32(handle)) => handle.hwnd.get() as _,
        _ => std::ptr::null_mut(),
    }
}
struct Desk {
    tx: UnboundedSender<Command>,
    state: Arc<Mutex<View>>,
    url: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    name: Entity<InputState>,
    surface: Rc<Surface>,
    keyboard: bool,
    options: bool,
    mods: Rc<RefCell<BTreeSet<u16>>>,
    confirm: Option<String>,
    monitor_modes_expanded: bool,
    activation: u64,
    last_snapshot: View,
}
impl Desk {
    fn make(
        s: Settings,
        state: Arc<Mutex<View>>,
        tx: UnboundedSender<Command>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let surface =
            Rc::new(Surface::new(owner(w), tx.clone()).expect("create Windows video surface"));
        let _ = tx.send(Command::Hwnd {
            value: surface.hwnd as usize,
        });
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let Some(this) = this.upgrade() else { break };
                this.update(cx, |s, cx| {
                    if *s.state.lock().unwrap() != s.last_snapshot {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        Self {
            tx,
            state,
            surface,
            keyboard: false,
            options: false,
            confirm: None,
            monitor_modes_expanded: false,
            activation: 0,
            last_snapshot: View::default(),
            mods: Default::default(),
            url: cx.new(|cx| InputState::new(w, cx).default_value(s.server)),
            user: cx.new(|cx| InputState::new(w, cx).default_value(s.user)),
            password: cx.new(|cx| InputState::new(w, cx).masked(true)),
            name: cx.new(|cx| InputState::new(w, cx).default_value(s.name)),
        }
    }
    fn action(
        &self,
        title: impl Into<SharedString>,
        primary: bool,
        cmd: impl Fn() -> Command + 'static,
    ) -> AnyElement {
        let tx = self.tx.clone();
        btn(title, primary, move |_, _| {
            let _ = tx.send(cmd());
        })
        .into_any_element()
    }
    fn remote(&self, title: impl Into<SharedString>, payload: Value) -> AnyElement {
        self.action(title, false, move || Command::Remote {
            payload: payload.clone(),
        })
    }
    fn login(&self, cx: &Context<Self>) -> Div {
        let weak = cx.weak_entity();
        panel()
            .w(px(440.))
            .gap_4()
            .child(div().text_xl().child("登录设备账号"))
            .child(field("账号服务", &self.url))
            .child(field("用户名", &self.user))
            .child(field("密码", &self.password))
            .child(field("这台电脑的设备名称", &self.name))
            .child(btn("登录", true, move |w, cx| {
                let _ = weak.update(cx, |this, cx| {
                    let val = |s: &Entity<InputState>| s.read(cx).value().to_string();
                    let _ = this.tx.send(Command::Login {
                        server: val(&this.url),
                        user: val(&this.user),
                        password: val(&this.password),
                        name: val(&this.name),
                    });
                    this.password.update(cx, |s, c| s.set_value("", w, c));
                });
            }))
    }
    fn devices(&self, v: &View, cx: &Context<Self>) -> Div {
        let mut list = panel().flex_1().min_w(px(340.)).child(
            row()
                .justify_between()
                .child(div().text_xl().child("我的设备"))
                .child(self.action("刷新", false, || Command::Refresh)),
        );
        for d in v.devices.iter().filter(|d| d.id != v.device) {
            let id = d.id.clone();
            let weak = cx.weak_entity();
            let mut actions = row();
            if d.online && d.kind != "client" {
                let id = id.clone();
                actions =
                    actions.child(self.action(format!("连接 {}", d.name), true, move || {
                        Command::Connect { id: id.clone() }
                    }));
            }
            let rid = id.clone();
            if self.confirm.as_deref() == Some(id.as_str()) {
                actions = actions.child(self.action("确认撤销", false, move || {
                    Command::Revoke { id: rid.clone() }
                }));
            } else {
                actions = actions.child(btn(format!("撤销 {}", d.name), false, move |_, c| {
                    let _ = weak.update(c, |t, c| {
                        t.confirm = Some(rid.clone());
                        c.notify()
                    });
                }));
            }
            list = list.child(
                row()
                    .id(d.id.clone())
                    .py_2()
                    .border_t_1()
                    .border_color(rgb(0xe2e8e8))
                    .justify_between()
                    .child(div().flex().flex_col().child(d.name.clone()).child(label(
                        if d.online {
                            "桌面代理在线"
                        } else if d.service_online {
                            "电脑已开机 · 等待用户桌面"
                        } else {
                            "离线"
                        },
                    )))
                    .child(actions),
            );
        }
        if !v.devices.iter().any(|d| d.id != v.device) {
            list = list.child(label("在另一台电脑登录同一账号后，即可在这里连接。"));
        }
        let enabled = v.allow;
        let privacy = v.privacy;
        let relay = v.relay;
        let software = v.force_software;
        let boot = std::env::current_exe()
            .is_ok_and(|p| p.with_file_name("startup-status.json").is_file());
        let local = panel()
            .w(px(322.))
            .child(div().text_xl().child("本机设置"))
            .child(v.name.clone())
            .child(label(format!("登录账号 · {}", v.user)))
            .when(v.viewer_only, |p| p.child(label("本机仅作主控")))
            .when(!v.viewer_only, |p| {
                p.child(self.action(
                    if enabled {
                        "关闭被控"
                    } else {
                        "允许本机被控"
                    },
                    !enabled,
                    move || Command::Allow { enabled: !enabled },
                ))
                .child(self.action(
                    if privacy {
                        "连接时防窥 · 已开启"
                    } else {
                        "连接时防窥 · 已关闭"
                    },
                    false,
                    move || Command::Privacy { enabled: !privacy },
                ))
            })
            .child(self.action(
                if relay {
                    "仅用中继 · 已开启"
                } else {
                    "优先 UDP 直连"
                },
                false,
                move || Command::Relay { enabled: !relay },
            ))
            .child(label("防窥恢复快捷键   Ctrl + Alt + Shift + F10"))
            .child(self.action(
                if software {
                    "编解码 · 强制软件"
                } else {
                    "编解码 · 自动选择"
                },
                false,
                move || Command::SoftwareVideo { enabled: !software },
            ))
            .child(self.action("检测防窥驱动", false, || Command::CheckPrivacyDisplay))
            .when(
                !v.viewer_only && (enabled || boot) && crate::boot_status::available(),
                |p| {
                    p.child(self.action(
                        if boot {
                            "停用开机状态上报"
                        } else {
                            "配置开机状态上报"
                        },
                        false,
                        move || Command::StartupStatus { enabled: !boot },
                    ))
                },
            )
            .child(self.action("退出账号", false, || Command::Logout));
        div().flex().items_start().gap_4().child(list).child(local)
    }
    fn session_tools(&self, v: &View, cx: &Context<Self>) -> Div {
        let tx = self.tx.clone();
        let weak = cx.weak_entity();
        let keys = cx.weak_entity();
        let mut tools = row().child(self.action("结束会话", true, || Command::End));
        if !v.host {
            let muted = v.muted;
            tools = tools
                .child(btn("全屏", false, |w, _| w.toggle_fullscreen()))
                .child(btn("虚拟键盘", false, move |_, c| {
                    let _ = keys.update(c, |t, c| {
                        t.keyboard = !t.keyboard;
                        t.mods.borrow_mut().clear();
                        c.notify();
                    });
                }))
                .child(btn("显示设置", false, move |_, c| {
                    let _ = weak.update(c, |t, c| {
                        t.options = !t.options;
                        c.notify();
                    });
                }))
                .child(self.action(
                    if muted { "取消静音" } else { "静音" },
                    false,
                    move || Command::Mute { enabled: !muted },
                ));
        }
        if v.secure {
            return tools;
        }
        tools
            .child(btn("发送文件", false, move |w, _| {
                if let Some(path) = pick_file(owner(w)) {
                    let _ = tx.send(Command::File { path });
                }
            }))
            .child(self.action("取消传输", false, || Command::CancelFiles))
    }
    fn settings(&self, v: &View, cx: &Context<Self>) -> Div {
        let mut screens = row().child(label("远端显示器"));
        for m in &v.screens {
            if let Some(id) = m["id"].as_str() {
                screens = screens.child(self.remote(
                    format!(
                        "{} {}",
                        if v.screen == id { "●" } else { "○" },
                        m["name"].as_str().unwrap_or(id)
                    ),
                    json!({"op":"monitor","device":id}),
                ));
            }
        }
        let mut quality = row().child(label("串流画质"));
        for (name, p) in [("720p30", "low"), ("1080p60", "balanced"), ("4K60", "high")] {
            if p != "low"
                && (v.host_video.as_ref().is_some_and(|c| c.compatibility)
                    || v.stats["path"] == "relay")
            {
                continue;
            }
            quality = quality.child(self.remote(name, json!({"op":"quality","profile":p})));
        }
        let show = cx.weak_entity();
        let mut modes_row = row().child(btn("桌面分辨率", false, move |_, cx| {
            let _ = show.update(cx, |s, c| {
                s.monitor_modes_expanded = !s.monitor_modes_expanded;
                c.notify()
            });
        }));
        if self.monitor_modes_expanded {
            for m in &v.modes {
                let (w, h, hz) = (
                    m["width"].as_u64().unwrap_or(0),
                    m["height"].as_u64().unwrap_or(0),
                    m["hz"].as_u64().unwrap_or(0),
                );
                modes_row = modes_row
                    .child(self.remote(format!("{w}×{h} {hz}Hz"), json!({"op":"mode","mode":m})));
            }
        }
        let active = v.privacy_active;
        panel()
            .child(screens)
            .child(quality)
            .child(modes_row)
            .child(row().child(self.remote(
                if active {
                    "退出防窥"
                } else {
                    "开启防窥"
                },
                json!({"op":"privacy","enabled":!active}),
            )))
    }
}
impl Render for Desk {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let v = self.state.lock().unwrap().clone();
        self.last_snapshot.clone_from(&v);
        if v.shutdown {
            cx.quit();
        }
        if v.activation != self.activation {
            self.activation = v.activation;
            cx.activate(true);
            window.activate_window();
        }
        let session = !v.session.is_empty();
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0xf1f5f5))
            .text_color(rgb(0x152e36))
            .font_family("Microsoft YaHei UI");
        root = root.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .h(px(56.))
                .flex_shrink_0()
                .px_5()
                .bg(rgb(0x113b3a))
                .text_color(rgb(0xffffff))
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("DeskStream"),
                )
                .child(div().text_sm().child(if v.online {
                    "●  账号服务在线"
                } else {
                    "○  未连接账号服务"
                })),
        );
        if !session || v.host || v.secure {
            self.surface.hide();
        }
        if !session {
            self.keyboard = false;
            self.options = false;
            let content = if v.signed {
                self.devices(&v, cx)
            } else {
                self.login(cx)
            };
            root = root.child(
                div()
                    .id("home-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_5()
                    .child(content),
            );
        } else {
            root = root.child(div().px_4().py_2().child(self.session_tools(&v, cx)));
            if self.options && !v.host && !v.secure {
                root = root.child(
                    div()
                        .id("session-settings")
                        .max_h(px(210.))
                        .overflow_y_scroll()
                        .child(self.settings(&v, cx)),
                );
            }
            if v.host {
                root = root.child(
                    div().flex_1().p_5().child(
                        panel()
                            .child(div().text_xl().child("这台电脑正在被控制"))
                            .child(label("可以随时在本机结束此会话。")),
                    ),
                );
            } else if v.secure {
                self.keyboard = false;
                self.mods.borrow_mut().clear();
                root = root.child(div().flex_1().p_5().child(panel().child(
                    "被控机已锁定或正在显示 Windows 安全桌面。用户返回普通桌面后可继续控制。",
                )));
            } else {
                let surface = self.surface.clone();
                surface.set_video(v.width, v.height);
                root = root.child(
                    div().flex_1().min_h(px(48.)).bg(rgb(0x101b20)).child(
                        canvas(
                            move |bounds, w, _| {
                                let scale = w.scale_factor();
                                let to_px = |x: Pixels| (f32::from(x) * scale).round() as i32;
                                surface.place(
                                    to_px(bounds.origin.x),
                                    to_px(bounds.origin.y),
                                    to_px(bounds.size.width),
                                    to_px(bounds.size.height),
                                );
                            },
                            |_, _, _, _| {},
                        )
                        .size_full(),
                    ),
                );
                if self.keyboard {
                    root = root.child(keyboard(self.tx.clone(), self.mods.clone()));
                }
            }
        }
        let stats = if session {
            let codec = v
                .host_video
                .as_ref()
                .map(|video| {
                    format!(
                        "{} / {}{}",
                        video.capture_source,
                        video.encoder,
                        if video.compatibility {
                            " · 软件 720p30 档"
                        } else {
                            ""
                        }
                    )
                })
                .unwrap_or_default();
            let decoder = v.stats["decoder"].as_str().unwrap_or("");
            format!(
                "{codec} {decoder}   {}  {}×{}  {:.0} fps   {:.1} Mbps   RTT {}   {}",
                v.stats["path"].as_str().unwrap_or("协商中"),
                v.width,
                v.height,
                v.stats["fps"].as_f64().unwrap_or(0.),
                v.stats["kbps"].as_f64().unwrap_or(0.) / 1000.,
                v.stats["rtt_ms"]
                    .as_f64()
                    .map(|ms| format!("{ms:.0} ms"))
                    .unwrap_or_else(|| "—".into()),
                v.transfer
            )
        } else {
            String::new()
        };
        root.child(
            row()
                .px_4()
                .py_2()
                .justify_between()
                .bg(rgb(0xe2eae9))
                .child(label(v.status))
                .child(label(stats)),
        )
    }
}
pub fn run(s: Settings, state: Arc<Mutex<View>>, tx: UnboundedSender<Command>) {
    application().with_assets(assets::Assets).run(move |cx| {
        init(cx);
        let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
        let opt = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("DeskStream · 远程桌面".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let _view = gpui_kit::open_window(opt, cx, |w, c| {
            c.new(|c| Desk::make(s, state, tx.clone(), w, c))
        })
        .expect("打开 DeskStream 窗口");
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
