mod devices;
mod connection_stats;
mod lock_screen;
mod session_window;
use session_window::SessionView;
mod windows;
#[cfg(test)]
mod fullscreen_test;
mod home_drag;
#[cfg(test)]
mod home_drag_test;
use crate::{
    profile::Settings,
    runtime::{Command, View},
    surface::{Surface, pick_files},
};
use devices::HomePage;
use gpui_kit::{
    component::button::{Button, ButtonVariants},
    component::input::{Input, InputState},
    prelude::FluentBuilder,
    *,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc::UnboundedSender;
use windows::{ViewerSlot, close_viewer_window, window_controls};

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
    device_query: Entity<InputState>,
    online_only: bool,
    viewer: Rc<ViewerSlot>,
    open_error: Option<String>,
    host_files: bool,
    host_details: bool,
    confirm: Option<String>,
    home: HomePage,
    last_snapshot: View,
}
impl Desk {
    fn make(
        s: Settings,
        viewer: Rc<ViewerSlot>,
        state: Arc<Mutex<View>>,
        tx: UnboundedSender<Command>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        home_drag::install(owner(w));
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
        let device_query = cx.new(|cx| InputState::new(w, cx).placeholder("搜索设备名称"));
        cx.subscribe(
            &device_query,
            |this, _, event: &gpui_kit::component::input::InputEvent, cx| {
                if matches!(event, gpui_kit::component::input::InputEvent::Change) {
                    this.home = HomePage::All;
                    this.confirm = None;
                    cx.notify();
                }
            },
        )
        .detach();
        Self {
            device_query,
            online_only: false,
            tx,
            state,
            viewer,
            open_error: None,
            host_files: false,
            host_details: false,
            confirm: None,
            home: HomePage::LastDevice,
            last_snapshot: View::default(),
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
    fn login(&self, cx: &Context<Self>) -> Div {
        let weak = cx.weak_entity();
        panel()
            .w_full()
            .max_w(px(440.))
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
    fn local_settings(&self, v: &View) -> Div {
        let enabled = v.allow;
        let privacy = v.privacy;
        let relay = v.relay;
        let software = v.force_software;
        let boot = std::env::current_exe()
            .is_ok_and(|p| p.with_file_name("startup-status.json").is_file());
        panel()
            .max_w(px(560.))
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
            .when(!v.viewer_only && crate::boot_status::available(), |panel| {
                panel.child(self.action("检查 Windows 锁屏状态", false, || Command::CheckLockConsole))
            })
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
            .child(self.action("退出账号", false, || Command::Logout))
    }
}
fn file_panel(v: &View, sender: &UnboundedSender<Command>) -> Div {
    let tx = sender.clone();
    let action = |caption: &'static str, command: fn() -> Command| {
        let tx = sender.clone();
        btn(caption, false, move |_, _| {
            let _ = tx.send(command());
        })
    };
    let mut panel = panel().child("文件传输");
    if v.secure {
        return panel.child(label("Windows 安全桌面期间暂停文件传输"));
    }
    if !v.channel || !v.control_ready {
        return panel.child(label("正在等待远端桌面就绪…"));
    }
    let drop_tx = tx.clone();
    panel = panel
        .child(
            div()
                .id("file-drop-area")
                .p_3()
                .rounded_lg()
                .bg(rgb(0xebf2fc))
                .child("把文件拖到这里，或用下方按钮选择多个文件")
                .on_drop(move |paths: &ExternalPaths, _, _| {
                    let _ = drop_tx.send(Command::QueueFiles {
                        paths: paths.0.to_vec(),
                    });
                }),
        )
        .child(
            row()
                .child(btn("发送文件", true, move |w, _| {
                    let paths = pick_files(owner(w));
                    if !paths.is_empty() {
                        let _ = tx.send(Command::QueueFiles { paths });
                    }
                }))
                .child(action("打开接收目录", || Command::OpenInbox))
                .when(
                    !v.file_progress.is_empty() || !v.queued_files.is_empty(),
                    |r| r.child(action("取消传输", || Command::CancelFiles)),
                ),
        );
    for f in &v.file_progress {
        let fraction = if f.total == 0 {
            0.
        } else {
            (f.bytes as f32 / f.total as f32).min(1.)
        };
        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(format!(
                    "{}  {}",
                    if f.sending { "发送" } else { "接收" },
                    f.name
                ))
                .child(
                    div().h(px(4.)).rounded_full().bg(rgb(0xe1e6ed)).child(
                        div()
                            .h_full()
                            .w(relative(fraction))
                            .rounded_full()
                            .bg(rgb(0x377cba)),
                    ),
                )
                .child(label(format!(
                    "{:.0}%   {:.2} / {:.2} MiB",
                    fraction * 100.,
                    f.bytes as f64 / 1048576.,
                    f.total as f64 / 1048576.
                ))),
        );
    }
    for name in &v.queued_files {
        panel = panel.child(label(format!("等待发送   {name}")));
    }
    for name in &v.recent_files {
        panel = panel.child(label(name.clone()));
    }
    panel
}
impl Render for Desk {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let v = self.state.lock().unwrap().clone();
        if self.last_snapshot.signed && !v.signed {
            self.online_only = false;
            self.home = HomePage::LastDevice;
            self.confirm = None;
            self.device_query
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        if self.last_snapshot.session != v.session || v.secure {
            self.host_files = false;
            self.host_details = false;
        }
        self.last_snapshot.clone_from(&v);
        if v.shutdown {
            cx.quit();
        }
        let mut root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0xf8fafc))
            .text_color(rgb(0x182234))
            .font_family("Microsoft YaHei UI")
            .child(devices::brand_header(&v));
        if v.host && !v.session.is_empty() {
            let files = cx.weak_entity();
            let details = cx.weak_entity();
            root = root.child(
                row()
                    .px_4()
                    .py_2()
                    .bg(rgb(0xe1edf9))
                    .child("这台电脑正在被控制")
                    .when(!v.secure, |r| {
                        r.child(btn("文件传输", self.host_files, move |_, cx| {
                            let _ = files.update(cx, |desk, cx| {
                                desk.host_files = !desk.host_files;
                                desk.host_details = false;
                                cx.notify();
                            });
                        }))
                        .child(btn(
                            "连接详情",
                            self.host_details,
                            move |_, cx| {
                                let _ = details.update(cx, |desk, cx| {
                                    desk.host_details = !desk.host_details;
                                    desk.host_files = false;
                                    cx.notify();
                                });
                            },
                        ))
                    })
                    .child(self.action("结束会话", false, || Command::End)),
            );
            if self.host_files {
                root = root.child(file_panel(&v, &self.tx));
            }
            if self.host_details {
                root = root.child(panel().child(session_window::diagnostics(&v)));
            }
        }
        root.child(self.devices(&v, cx)).child(
            div()
                .flex_shrink_0()
                .px_4()
                .py_1()
                .border_t_1()
                .border_color(rgb(0xe1e7ec))
                .child(label(self.open_error.clone().unwrap_or(v.status))),
        )
    }
}

pub fn run(s: Settings, state: Arc<Mutex<View>>, tx: UnboundedSender<Command>, background: bool) {
    application().with_quit_mode(QuitMode::Explicit).with_assets(assets::Assets).run(move |cx| {
        init(cx);
        let viewer = ViewerSlot::watch(state.clone(), tx.clone(), cx);
        let lifecycle_state = state.clone();
        let open = move |cx: &mut App| {
            let mut settings = s.clone();
            let current = state.lock().unwrap();
            if !current.server.is_empty() {
                settings.server.clone_from(&current.server);
                settings.user.clone_from(&current.user);
                settings.name.clone_from(&current.name);
            }
            drop(current);
            let opt = windows::options(crate::branding::HOME_TITLE, size(px(1080.), px(720.)), cx);
            gpui_kit::open_window(opt, cx, |w, app| {
                app.new(|cx| Desk::make(settings, viewer.clone(), state.clone(), tx.clone(), w, cx))
            }).expect("打开 NN远程 窗口").0
        };
        let mut home: Option<AnyWindowHandle> = if background { None } else { Some(open(cx)) };
        if !background { cx.activate(true); }
        // This watcher belongs to the application, not a window. It survives ×,
        // and opens the launcher only when a second invocation requests it.
        cx.spawn(async move |cx| {
            let mut activation = 0;
            loop {
                cx.background_executor().timer(Duration::from_millis(180)).await;
                let (shutdown, request) = {
                    let view = lifecycle_state.lock().unwrap();
                    (view.shutdown, view.activation)
                };
                if shutdown {
                    cx.update(|cx| cx.quit());
                    break;
                }
                if request != activation {
                    activation = request;
                    cx.update(|cx| {
                        if home.is_none_or(|h| !cx.windows().iter().any(|w| w.window_id() == h.window_id())) {
                            home = Some(open(cx));
                        }
                        if let Some(handle) = home {
                            let _ = handle.update(cx, |_, w, _| w.activate_window());
                        }
                        cx.activate(true);
                    });
                }
            }
        }).detach();
    });
}

#[cfg(test)]
mod lifecycle_test {
    use super::{run, Settings, View, Arc, Mutex, Duration};
    #[test]
    #[ignore = "isolated desktop fixture; open/close twice using the local test command file"]
    fn background_launcher_waits_for_explicit_activation_and_survives_close() {
        let command = std::env::var_os("DESKSTREAM_LIFECYCLE_PROBE").expect("fixture command path");
        let state = Arc::new(Mutex::new(View { allow: true, name: "关闭窗口回归测试".into(), ..Default::default() }));
        let worker = state.clone();
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let completed = finished.clone();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let probe = std::thread::spawn(move || {
            let until = std::time::Instant::now() + Duration::from_secs(240);
            while std::time::Instant::now() < until {
                match std::fs::read_to_string(&command).unwrap_or_default().trim() {
                    "open1" => worker.lock().unwrap().activation = 1,
                    "open2" => worker.lock().unwrap().activation = 2,
                    "shutdown" => {
                        completed.store(true, std::sync::atomic::Ordering::SeqCst);
                        break;
                    },
                    _ => {},
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            worker.lock().unwrap().shutdown = true;
        });
        run(Settings::default(), state, tx, true);
        assert!(finished.load(std::sync::atomic::Ordering::SeqCst), "the launcher terminated before the background test finished");
        probe.join().unwrap();
    }
}
