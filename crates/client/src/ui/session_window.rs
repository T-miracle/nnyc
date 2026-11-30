use super::windows::CAPTION_CONTROLS_WIDTH;
use super::{close_viewer_window, file_panel, window_controls};
use crate::{
    keyboard::keyboard,
    runtime::{Command, View},
    surface::Surface,
};
use gpui_kit::{
    assets::IconName,
    component::{
        Disableable, Selectable,
        button::{Button, ButtonVariants},
        slider::{Slider, SliderScale, SliderState},
        switch::Switch,
    },
    prelude::FluentBuilder,
    *,
};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::UnboundedSender;

// Keep these Lucide assets available in the installed client, including offline sessions.
gpui_kit::assets::icon_assets!(
    SessionIcons,
    [
        Monitor,
        Laptop,
        SlidersHorizontal,
        Images,
        Volume2,
        VolumeX,
        ShieldCheck,
        Wrench,
        LogOut,
        Maximize,
        Minimize,
        ArrowRightLeft,
        ChevronLeft,
        ChevronRight,
        Check,
        Keyboard,
        FolderOpen,
        Activity,
        Network,
        X,
        LockKeyhole,
        LoaderCircle,
    ]
);

fn icon(name: IconName, size: f32) -> Svg {
    let data = SessionIcons
        .load(&name.path())
        .expect("embedded icon catalog")
        .expect("session icon");
    svg()
        .data(&data)
        .text_color(rgb(0x334155))
        .flex_shrink_0()
        .size(px(size))
}

const BAR: f32 = 42.;
const GAP: f32 = 6.;
const TOOLBAR_GAP: f32 = 8.;
const ROOT_WIDTH: f32 = 202.;
const BITRATE_PRESETS_MBPS: [u32; 3] = [30, 14, 8];

fn bitrate_slider(kbps: u32, maximum_kbps: u32) -> SliderState {
    let min = desk_stream_settings::MIN_CUSTOM_MBPS;
    let max = maximum_kbps / 1000;
    let mbps = (kbps.saturating_add(500) / 1000).clamp(min, max);
    SliderState::new()
        .min(min as f32)
        .max(max as f32)
        .step(1.)
        .scale(if max > min {
            SliderScale::Logarithmic
        } else {
            SliderScale::Linear
        })
        .default_value(mbps as f32)
}

#[cfg(test)]
mod bitrate_tests {
    use super::bitrate_slider;

    #[test]
    fn editor_opens_at_saved_rate_with_peer_range_and_integer_steps() {
        for (saved, peer_max, initial) in [
            (30_000, 500_000, 30.),
            (31_000, 500_000, 31.),
            (125_000, 38_000, 38.),
            (250, 500_000, 1.),
            (30_000, 1_000, 1.),
        ] {
            let slider = bitrate_slider(saved, peer_max);
            assert_eq!(slider.value().end(), initial);
            assert_eq!(slider.min_value(), 1.);
            assert_eq!(slider.max_value(), (peer_max / 1000) as f32);
            assert_eq!(slider.step_value(), 1.);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Menu {
    Main,
    Display,
    Modes,
    Quality,
    Bitrate,
    Audio,
    Security,
    Tools,
    Files,
    Connection,
}
impl Menu {
    fn title(self) -> &'static str {
        match self {
            Self::Main => "控制中心",
            Self::Display => "显示设置",
            Self::Modes => "桌面分辨率",
            Self::Quality => "画质",
            Self::Bitrate => "自定义码率",
            Self::Audio => "声音",
            Self::Security => "安全",
            Self::Tools => "工具",
            Self::Files => "文件传输",
            Self::Connection => "连接详情",
        }
    }
    fn parent(self) -> Self {
        match self {
            Self::Modes => Self::Display,
            Self::Bitrate => Self::Quality,
            Self::Files | Self::Connection => Self::Tools,
            _ => Self::Main,
        }
    }
}

#[derive(Clone, Copy)]
struct MenuCard {
    right: f32,
    width: f32,
    height: f32,
}
#[derive(Clone, Copy)]
struct MenuBounds {
    root: Option<MenuCard>,
    detail: Option<MenuCard>,
}

impl MenuBounds {
    fn at(menu: Menu, window: Size<Pixels>) -> Self {
        let available = (f32::from(window.width) - GAP * 2.).max(1.);
        let height = (f32::from(window.height) - BAR - GAP * 2.).max(1.);
        let detail_width: f32 = if menu == Menu::Files { 352. } else { 272. };
        let detail_height: f32 = match menu {
            Menu::Quality | Menu::Files | Menu::Modes => 476.,
            Menu::Security => 160.,
            _ => 342.,
        };
        let both = menu != Menu::Main && available >= ROOT_WIDTH + GAP + detail_width;
        let span = if both { ROOT_WIDTH + GAP + detail_width } else if menu == Menu::Main { ROOT_WIDTH } else { detail_width };
        let right = (available + GAP - span).clamp(GAP, CAPTION_CONTROLS_WIDTH + TOOLBAR_GAP);
        Self {
            root: (both || menu == Menu::Main).then_some(MenuCard {
                right, width: ROOT_WIDTH.min(available), height: height.min(342.),
            }),
            detail: (menu != Menu::Main).then_some(MenuCard {
                right: if both { right + ROOT_WIDTH + GAP } else { right },
                width: detail_width.min(available), height: height.min(detail_height),
            }),
        }
    }
}

fn menu_card(bounds: MenuCard) -> Div {
    div().absolute().occlude().right(px(bounds.right)).top(px(GAP))
        .w(px(bounds.width)).h(px(bounds.height)).flex().overflow_hidden()
        .bg(rgb(0xffffff)).rounded_lg().border_1().border_color(rgb(0xcbd3dc))
}

pub(super) struct SessionView {
    surface: Rc<Surface>,
    state: Arc<Mutex<View>>,
    tx: UnboundedSender<Command>,
    peer: String,
    menu: Option<Menu>,
    keyboard_open: bool,
    modifiers: Rc<RefCell<BTreeSet<u16>>>,
    menu_focus: FocusHandle,
    lock_panel: super::lock_screen::LockPanel,
    bitrate_slider: Entity<SliderState>,
    connected_at: Option<Instant>,
    shown_second: u64,
    snapshot: View,
}

impl SessionView {
    pub(super) fn new(
        surface: Rc<Surface>,
        state: Arc<Mutex<View>>,
        tx: UnboundedSender<Command>,
        peer: String,
        files: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut shortcuts = surface.fullscreen_shortcuts();
        cx.spawn_in(window, async move |this, cx| {
            while shortcuts.recv().await.is_some() {
                if this.update_in(cx, |view, window, cx| view.toggle_fullscreen(window, cx)).is_err() { break; }
            }
        }).detach();
        cx.spawn(async |this, cx| {
            // Ordinary video presents directly to its child window. Login pictures
            // are painted by GPUI; their paint acknowledgement drives the next update.
            let mut interval = Duration::from_millis(200);
            loop {
                cx.background_executor().timer(interval).await;
                let Some(this) = this.upgrade() else { break };
                this.update(cx, |view, cx| {
                    let second = view.connected_at.map_or(0, |t| t.elapsed().as_secs());
                    let current = view.state.lock().unwrap();
                    interval = Duration::from_millis(if current.channel && !current.host { 16 } else { 200 });
                    if second != view.shown_second || current.ui_revision != view.snapshot.ui_revision {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
        let bitrate_slider = cx.new(|_| {
            bitrate_slider(
                desk_stream_settings::DEFAULT_KBPS,
                desk_stream_settings::MAX_CUSTOM_MBPS * 1000,
            )
        });
        cx.observe(&bitrate_slider, |_, _, cx| cx.notify()).detach();
        cx.on_release(|view, cx| view.lock_panel.clear(cx,None)).detach();
        Self {
            surface,
            state,
            tx,
            peer,
            menu: files.then_some(Menu::Files),
            keyboard_open: false,
            modifiers: Default::default(),
            menu_focus: cx.focus_handle(),
            lock_panel: super::lock_screen::LockPanel::new(cx.focus_handle()),
            bitrate_slider,
            connected_at: None,
            shown_second: 0,
            snapshot: View::default(),
        }
    }

    pub(super) fn show_files(&mut self, cx: &mut Context<Self>) {
        self.open_menu(Menu::Files);
        cx.notify();
    }

    fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.keyboard_open = false;
        window.toggle_fullscreen();
        cx.notify();
    }

    fn open_menu(&mut self, page: Menu) {
        if self.menu.is_none() {
            self.modifiers.borrow_mut().clear();
            if self.snapshot.control_ready && !self.snapshot.secure {
                self.send(Command::Remote {
                    payload: json!({"op":"release"}),
                });
            }
        }
        self.menu = Some(page);
    }

    fn send(&self, command: Command) {
        let _ = self.tx.send(command);
    }

    fn receives_video(&self, v: &View) -> bool {
        !v.host && v.peer == self.peer && !v.session.is_empty()
    }

    fn accepts_input(&self, v: &View) -> bool {
        self.receives_video(v) && v.channel && (v.control_ready || v.input_on_present) && !v.secure
    }

    fn screen_tab(&self, index: usize, screen: &Value, v: &View) -> Option<Button> {
        let id = screen["id"].as_str()?.to_owned();
        let title = format!("显示屏 {}", index + 1);
        let selected = v.switching_to.as_ref().unwrap_or(&v.screen) == &id;
        let tx = self.tx.clone();
        let name = screen["name"].as_str().unwrap_or(&id);
        let tip = format!("{}　{} × {}", name, screen["width"], screen["height"]);
        Some(
            Button::new(("session-monitor", index))
                .ghost()
                .role(Role::Tab)
                .accessibility_label(title.clone())
                .selected(selected)
                .disabled(!(self.accepts_input(v) || (self.receives_video(v) && v.channel && !v.secure && v.switching_to.is_some())))
                .tooltip(tip)
                .min_w(px(92.))
                .h(px(32.))
                .rounded(px(7.))
                .when(selected, |b| b.bg(rgb(0xffffff)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon(IconName::Monitor, 15.))
                        .child(title),
                )
                .on_click(move |_, _, _| {
                    if !selected {
                        let _ = tx.send(Command::Remote {
                            payload: json!({"op":"monitor","device":id}),
                        });
                    }
                }),
        )
    }

    fn toolbar(&self, v: &View, compact: bool, cx: &Context<Self>) -> Div {
        let name = v
            .devices
            .iter()
            .find(|d| d.id == self.peer)
            .map_or("远程桌面", |d| d.name.as_str());
        let weak = cx.weak_entity();
        let mut tabs = div()
            .id("monitor-tabs")
            .role(Role::TabList)
            .aria_label("远端显示器")
            .flex()
            .items_center()
            .min_w_0()
            .max_w_full()
            .overflow_x_scroll()
            .gap_1();
        if v.peer == self.peer && !v.host && v.desktop_state.is_some_and(desk_windows::DesktopState::native_console) {
            tabs = tabs.child(div().flex().items_center().gap_2().px_3().h(px(32.)).rounded(px(7.))
                .bg(rgb(0xffffff)).child(icon(IconName::LockKeyhole, 15.)).child(if v.desktop_state == Some(desk_windows::DesktopState::SecureDesktop) { "Windows 安全桌面" } else { "Windows 登录" }));
        } else if v.peer == self.peer && !v.host {
            for (i, screen) in v.screens.iter().enumerate() {
                if let Some(tab) = self.screen_tab(i, screen, v) {
                    tabs = tabs.child(tab);
                }
            }
        }
        let clock = self.shown_second;
        let route = route(v);
        div()
            .flex()
            .items_center()
            .gap(px(TOOLBAR_GAP))
            .h(px(BAR))
            .pl_3()
            .pr_0()
            .w_full()
            .flex_shrink_0()
            .bg(rgb(0xe6eaef))
            .border_b_1()
            .border_color(rgb(0xcdd4dd))
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_shrink_0()
                    .gap_2()
                    .max_w(px(if compact { 86. } else { 175. }))
                    .child(icon(IconName::Laptop, 18.).text_color(rgb(0x3174cc)))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .truncate()
                            .child(name.to_owned()),
                    ),
            )
            .child(tabs)
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .min_w(px(8.))
                    .flex()
                    .items_center()
                    .pl_2()
                    .window_control_area(WindowControlArea::Drag)
                    .when(!compact && self.connected_at.is_some(), |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_xs()
                                .text_color(rgb(0x596779))
                                .child(icon(IconName::Network, 14.).text_color(rgb(0x139769)))
                                .child(route)
                                .child(super::connection_stats::duration(clock)),
                        )
                    }),
            )
            .child(
                Button::new("session-menu-toggle")
                    .ghost()
                    .accessibility_label("控制中心")
                    .toggled(self.menu.is_some())
                    .h(px(31.))
                    .rounded(px(7.))
                    .when(self.menu.is_some(), |b| b.bg(rgb(0xcbd4df)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon(IconName::SlidersHorizontal, 17.))
                            .child("控制中心"),
                    )
                    .on_click(move |_, window, cx| {
                        let _ = weak.update(cx, |s, cx| {
                            if s.menu.is_some() {
                                s.menu = None;
                            } else {
                                s.open_menu(Menu::Main);
                                s.menu_focus.focus(window, cx);
                            }
                            cx.notify();
                        });
                    }),
            )
            .child(window_controls())
    }

    fn item(
        &self,
        title: impl Into<SharedString>,
        symbol: Option<IconName>,
        selected: bool,
        drill: bool,
        cx: &Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Button {
        let title = title.into();
        let weak = cx.weak_entity();
        let content = div()
            .w_full()
            .min_w_0()
            .flex()
            .items_center()
            .gap_2()
            .text_sm()
            .child(
                div()
                    .w(px(20.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when_some(symbol.or(selected.then_some(IconName::Check)), |d, i| {
                        d.child(icon(i, 16.))
                    }),
            )
            .child(div().flex_1().truncate().child(title.clone()))
            .when(drill, |d| {
                d.child(icon(IconName::ChevronRight, 13.).text_color(rgb(0x778391)))
            });
        Button::new(title.clone())
            .ghost()
            .accessibility_label(title)
            .rounded(px(5.))
            .w_full()
            .h(px(34.))
            .px_2()
            .when(selected, |b| b.bg(rgb(0xe7edf5)))
            .child(content)
            .on_click(move |_, w, c| {
                let _ = weak.update(c, |s, c| {
                    on_click(s, w, c);
                    c.notify();
                });
            })
    }

    fn category(&self, menu: Menu, symbol: IconName, cx: &Context<Self>) -> Button {
        let current = self.menu;
        self.item(
            menu.title(),
            Some(symbol),
            current == Some(menu) || current.is_some_and(|s| s != Menu::Main && s.parent() == menu),
            true,
            cx,
            move |s, w, c| {
                s.open_menu(menu);
                s.menu_focus.focus(w, c);
            },
        )
    }

    fn main_menu(&self, v: &View, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let screens: Vec<_> = v
            .screens
            .iter()
            .filter_map(|screen| screen["id"].as_str())
            .collect();
        let next = screens
            .iter()
            .position(|&id| id == v.screen)
            .and_then(|at| screens.get((at + 1) % screens.len()))
            .map(|s| s.to_string());
        let ready = self.accepts_input(v);
        let fullscreen = window.is_fullscreen();
        menu_column("control-categories")
            .child(
                self.category(Menu::Display, IconName::Monitor, cx)
                    .disabled(!ready),
            )
            .child(
                self.item(
                    "切换下一个屏幕",
                    Some(IconName::ArrowRightLeft),
                    false,
                    false,
                    cx,
                    move |s, _, _| {
                        if let Some(id) = &next {
                            s.send(Command::Remote {
                                payload: json!({"op":"monitor","device":id}),
                            });
                        }
                        s.menu = None;
                    },
                )
                .disabled(!ready || screens.len() < 2),
            )
            .child(rule())
            .child(
                self.category(Menu::Quality, IconName::Images, cx)
                    .disabled(!ready),
            )
            .child(
                self.category(
                    Menu::Audio,
                    if v.muted {
                        IconName::VolumeX
                    } else {
                        IconName::Volume2
                    },
                    cx,
                )
                .disabled(!self.receives_video(v) || !v.channel),
            )
            .child(
                self.category(Menu::Security, IconName::ShieldCheck, cx)
                    .disabled(!ready),
            )
            .child(self.category(Menu::Tools, IconName::Wrench, cx))
            .child(rule())
            .child(
                self.item("显示连接信息", None, v.show_connection_overlay, false, cx, {
                    let visible = !v.show_connection_overlay;
                    move |s, _, _| s.send(Command::SetConnectionOverlay { visible })
                }).toggled(v.show_connection_overlay)
            )
            .child(self.item(
                if fullscreen { "退出全屏" } else { "全屏" },
                Some(if fullscreen {
                    IconName::Minimize
                } else {
                    IconName::Maximize
                }),
                false,
                false,
                cx,
                |s, w, cx| s.toggle_fullscreen(w, cx),
            ).tooltip("Ctrl+Alt+F"))
            .child(
                self.item(
                    "退出远控",
                    Some(IconName::LogOut),
                    false,
                    false,
                    cx,
                    |_, w, c| close_viewer_window(w, c),
                )
                .text_color(rgb(0xb13a38)),
            )
    }

    fn selection(
        &self,
        title: impl Into<SharedString>,
        checked: bool,
        cx: &Context<Self>,
        make: impl Fn() -> Command + 'static,
    ) -> Button {
        self.item(title, None, checked, false, cx, move |s, _, _| {
            s.send(make())
        })
        .toggled(checked)
    }

    fn submenu(&self, page: Menu, v: &View, cx: &Context<Self>) -> Stateful<Div> {
        let content = menu_column("control-options")
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(34.))
                    .px_1()
                    .flex_shrink_0()
                    .child(self.item_back(page, cx))
                    .child({
                        let weak = cx.weak_entity();
                        Button::new("dismiss-control-menu")
                            .ghost()
                            .compact()
                            .size(px(26.))
                            .accessibility_label("关闭菜单")
                            .child(icon(IconName::X, 14.))
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    s.menu = None;
                                    cx.notify();
                                });
                            })
                    }),
            )
            .child(rule());
        if v.secure && !matches!(page, Menu::Connection | Menu::Tools | Menu::Audio) {
            return content.child(section("Windows 安全桌面期间暂停操作"));
        }
        let ready = self.accepts_input(v);
        match page {
            Menu::Display => {
                let mut list = content;
                for (i, screen) in v.screens.iter().enumerate() {
                    let Some(id) = screen["id"].as_str() else {
                        continue;
                    };
                    let title = format!(
                        "切换到显示屏 {}　{} × {}",
                        i + 1,
                        screen["width"],
                        screen["height"]
                    );
                    let selected = id == v.screen;
                    let id = id.to_string();
                    list = list.child(
                        self.selection(title, selected, cx, move || Command::Remote {
                            payload: json!({"op":"monitor","device":id}),
                        })
                        .disabled(!ready),
                    );
                }
                list.child(rule()).child(
                    self.category(Menu::Modes, IconName::Monitor, cx)
                        .disabled(v.modes.is_empty() || !ready),
                )
            }
            Menu::Modes => {
                let mut list = content;
                let screen = v
                    .screens
                    .iter()
                    .find(|s| s["id"].as_str() == Some(&v.screen));
                for mode in &v.modes {
                    let (Some(w), Some(h), Some(hz)) = (
                        mode["width"].as_u64(),
                        mode["height"].as_u64(),
                        mode["hz"].as_u64(),
                    ) else {
                        continue;
                    };
                    let checked = screen.is_some_and(|s| {
                        s["width"] == mode["width"]
                            && s["height"] == mode["height"]
                            && s["current_hz"] == mode["hz"]
                    });
                    let mode = mode.clone();
                    list = list.child(
                        self.selection(format!("{w} × {h}　{hz} Hz"), checked, cx, move || {
                            Command::Remote {
                                payload: json!({"op":"mode","mode":mode}),
                            }
                        })
                        .disabled(!ready),
                    );
                }
                list
            }
            Menu::Quality => {
                let mut list = content;
                if v.supports_video_limits && ready {
                    let selected_kbps = v.video_limits.bitrate_kbps();
                    list = list.child(section("视频码率"));
                    for mbps in BITRATE_PRESETS_MBPS {
                        let kbps = mbps * 1000;
                        if kbps > v.maximum_bitrate_kbps() {
                            continue;
                        }
                        list = list.child(self.selection(
                            format!("{mbps} Mbps"),
                            selected_kbps == kbps,
                            cx,
                            move || Command::SetBitrate { kbps: Some(kbps) },
                        ));
                    }
                    let custom = !BITRATE_PRESETS_MBPS
                        .iter()
                        .any(|mbps| mbps * 1000 == selected_kbps);
                    let maximum = v.maximum_bitrate_kbps();
                    list = list.child(
                        self.item(
                            if custom {
                                format!("自定义码率　{} Mbps", f64::from(selected_kbps) / 1000.)
                            } else {
                                "自定义码率".to_owned()
                            },
                            None,
                            custom,
                            true,
                            cx,
                            move |s, w, cx| {
                                s.bitrate_slider.update(cx, |state, cx| {
                                    *state = bitrate_slider(selected_kbps, maximum);
                                    cx.notify();
                                });
                                s.open_menu(Menu::Bitrate);
                                s.menu_focus.focus(w, cx);
                            },
                        )
                        .accessibility_label("自定义码率")
                        .toggled(custom),
                    );
                    if let Some(actual) =
                        v.host_video.as_ref().and_then(|h| h.video_limits.as_ref())
                    {
                        list = list.child(section(format!(
                            "被控端确认上限　{} fps · {:.1} Mbps",
                            actual.fps,
                            actual.kbps as f64 / 1000.
                        )));
                        if let Some(target) = actual
                            .encoder_kbps
                            .filter(|&target| target > 0 && target != actual.kbps)
                        {
                            list = list.child(section(format!(
                                "编码器当前目标　{} Mbps",
                                f64::from(target) / 1000.
                            )));
                        }
                    }
                    list = list.child(rule());
                }
                list = list.child(section("串流画质"));
                let limited = v.host_video.as_ref().is_some_and(|h| h.compatibility)
                    || v.stats["path"] == "relay";
                for (title, preset) in [("720p", "low"), ("1080p", "balanced"), ("4K", "high")] {
                    if limited && preset != "low" {
                        continue;
                    }
                    list = list.child(
                        self.selection(title, v.quality == preset, cx, move || Command::Remote {
                            payload: json!({"op":"quality","profile":preset}),
                        })
                        .disabled(!ready),
                    );
                }
                if v.supports_video_limits && ready {
                    list = list.child(rule()).child(section("帧率上限"));
                    let max = v.maximum_frame_rate();
                    let selected = desk_stream_settings::selected_fps(v.video_limits.max_fps, max);
                    for fps in desk_stream_settings::FRAME_RATES
                        .into_iter()
                        .rev()
                        .filter(|&fps| fps <= max)
                    {
                        list = list.child(self.selection(
                            format!("{fps} fps"),
                            selected == fps,
                            cx,
                            move || Command::SetFrameRate { fps: Some(fps) },
                        ));
                    }
                    if max < desk_stream_settings::FRAME_RATES[0] {
                        list = list.child(section(format!("{max} fps（显示器上限）")));
                    }
                }
                list
            }
            Menu::Bitrate if ready && v.supports_video_limits => {
                let slider = self.bitrate_slider.read(cx);
                let mbps = slider.value().end().round() as u32;
                let min = slider.min_value() as u32;
                let max = slider.max_value() as u32;
                let adjust = |label: &'static str, symbol: &'static str, value: u32| {
                    let state = self.bitrate_slider.clone();
                    Button::new(label)
                        .ghost()
                        .compact()
                        .size(px(30.))
                        .accessibility_label(label)
                        .child(symbol)
                        .disabled(mbps == value)
                        .on_click(move |_, w, cx| {
                            state.update(cx, |s, cx| s.set_value(value as f32, w, cx))
                        })
                };
                content.child(
                    div()
                        .px_3()
                        .py_3()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_sm()
                                .child("视频码率")
                                .child(format!("{mbps} / {max} Mbps")),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(adjust("降低 1 Mbps", "−", mbps.saturating_sub(1).max(min)))
                                .child(
                                    Slider::new(&self.bitrate_slider)
                                        .accessibility_label("码率（Mbps）")
                                        .disabled(min == max)
                                        .bg(rgb(0x3478ee)),
                                )
                                .child(adjust("提高 1 Mbps", "+", (mbps + 1).min(max))),
                        )
                        .child(
                            Button::new("apply-bitrate")
                                .primary()
                                .w_full()
                                .accessibility_label("应用码率")
                                .child("应用码率")
                                .on_click(cx.listener(|s, _, _, cx| {
                                    let mbps =
                                        s.bitrate_slider.read(cx).value().end().round() as u32;
                                    s.send(Command::SetBitrate {
                                        kbps: Some(mbps * 1000),
                                    });
                                    s.open_menu(Menu::Quality);
                                    cx.notify();
                                })),
                        ),
                )
            }
            Menu::Bitrate => content.child(section("正在等待远端桌面就绪…")),
            Menu::Audio => {
                let muted = v.muted;
                let unavailable = !self.receives_video(v) || !v.channel;
                content
                    .child(
                        self.selection("播放远端声音", !muted, cx, || Command::Mute {
                            enabled: false,
                        })
                        .disabled(unavailable),
                    )
                    .child(
                        self.selection("静音", muted, cx, || Command::Mute { enabled: true })
                            .disabled(unavailable),
                    )
            }
            Menu::Security => {
                let active = v.privacy_active;
                let options = content.child(
                    self.item(
                        if active {
                            "退出防窥"
                        } else {
                            "开启防窥"
                        },
                        Some(IconName::ShieldCheck),
                        active,
                        false,
                        cx,
                        move |s, _, _| {
                            s.send(Command::Remote {
                                payload: json!({"op":"privacy","enabled":!active}),
                            });
                        },
                    )
                    .disabled(!ready),
                );
                let Some(lock) = v.remote_lock_on_session_end else {
                    return options.child(section("更新被控端后可设置退出锁屏"));
                };
                let commands = self.tx.clone();
                options
                    .child(
                        Switch::new("session-end-lock")
                            .px_2()
                            .py_2()
                            .label("退出远控时锁定被控电脑")
                            .accessibility_label(if lock {
                                "退出远控时锁定被控电脑，已开启"
                            } else {
                                "退出远控时锁定被控电脑，已关闭"
                            })
                            .checked(lock)
                            .color(rgb(0x3478ee))
                            .disabled(!ready)
                            .on_change(move |enabled, _, _| {
                                let _ = commands.send(Command::Remote {
                                    payload: json!({"op":"session_end_lock", "enabled":enabled}),
                                });
                            }),
                    )
                    .when(active, |list| list.child(section("防窥模式会在恢复实体屏前锁屏")))
            }
            Menu::Tools => content
                .child(
                    self.item(
                        if self.keyboard_open {
                            "收起虚拟键盘"
                        } else {
                            "虚拟键盘"
                        },
                        Some(IconName::Keyboard),
                        self.keyboard_open,
                        false,
                        cx,
                        |s, _, _| {
                            s.keyboard_open = !s.keyboard_open;
                            s.modifiers.borrow_mut().clear();
                            s.menu = None;
                        },
                    )
                    .disabled(!ready),
                )
                .child(
                    self.category(Menu::Files, IconName::FolderOpen, cx)
                        .disabled(v.secure),
                )
                .child(self.category(Menu::Connection, IconName::Activity, cx)),
            Menu::Files if ready => content.child(file_panel(v, &self.tx)),
            Menu::Files => content.child(section("正在等待远端桌面就绪…")),
            Menu::Connection => content.child(diagnostics(v)),
            _ => content,
        }
    }

    fn item_back(&self, page: Menu, cx: &Context<Self>) -> Button {
        let weak = cx.weak_entity();
        Button::new("control-back")
            .ghost()
            .rounded(px(5.))
            .compact()
            .accessibility_label("返回上一级")
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon(IconName::ChevronLeft, 14.))
                    .child(page.title()),
            )
            .on_click(move |_, _, cx| {
                let _ = weak.update(cx, |s, cx| {
                    s.menu = Some(page.parent());
                    cx.notify();
                });
            })
    }

    fn keyboard(&self, cx: &Context<Self>) -> Div {
        let weak = cx.weak_entity();
        div()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .bg(rgb(0xe6ebef))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .h(px(32.))
                    .px_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .child(icon(IconName::Keyboard, 15.))
                            .child("虚拟键盘"),
                    )
                    .child(
                        Button::new("close-virtual-keyboard")
                            .compact()
                            .ghost()
                            .accessibility_label("关闭虚拟键盘")
                            .child(icon(IconName::X, 15.))
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    s.keyboard_open = false;
                                    s.modifiers.borrow_mut().clear();
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .child(
                div()
                    .id("virtual-keyboard-scroll")
                    .overflow_x_scroll()
                    .child(keyboard(self.tx.clone(), self.modifiers.clone())),
            )
    }
}

fn menu_column(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .w_full()
        .h_full()
        .min_h_0()
        .flex()
        .flex_col()
        .items_stretch()
        .overflow_y_scroll()
        .p_1()
}
fn rule() -> Div {
    div()
        .h(px(1.))
        .w_full()
        .flex_shrink_0()
        .my_1()
        .bg(rgb(0xe7ebef))
}
fn section(title: impl Into<SharedString>) -> Div {
    div()
        .px_2()
        .py_1()
        .text_xs()
        .text_color(rgb(0x637386))
        .child(title.into())
}
fn route(v: &View) -> &'static str {
    super::connection_stats::path_label(&v.stats)
}

pub(super) fn diagnostics(v: &View) -> Div {
    let mut data = vec![("连接方式", route(v).to_owned())];
    if !v.status.is_empty() {
        data.push(("会话状态", v.status.clone()));
    }
    if let Some(backend) = v.stats["backend"].as_str() {
        data.push(("本机后端", backend.to_owned()));
    }
    if let Some(host) = &v.host_video {
        data.push(("被控端采集", host.capture_source.clone()));
        data.push(("视频编码", host.encoder.clone()));
        if host.compatibility {
            data.push(("兼容模式", "软件编码 · 720p30".into()));
        }
    }
    if let Some(decoder) = v.stats["decoder"].as_str() {
        data.push(("本机视频解码", decoder.to_owned()));
    }
    if v.width > 0 && v.height > 0 {
        data.push(("画面尺寸", format!("{} × {}", v.width, v.height)));
    }
    for (key, label, unit, scale) in [
        ("fps", "接收帧率", "fps", 1.),
        ("kbps", "视频码率", "Mbps", 0.001),
        (
            "rtt_ms",
            if v.stats["rtt_source"] == "data_channel" {
                "控制通道往返"
            } else {
                "网络往返"
            },
            "ms",
            1.,
        ),
        ("video_jitter_ms", "视频网络抖动", "ms", 1.),
        ("decode_ms", "解码管线耗时", "ms", 1.),
    ] {
        if let Some(x) = v.stats[key].as_f64() {
            data.push((label, format!("{:.2} {unit}", x * scale)));
        }
    }
    if let (Some(rx), Some(lost)) = (
        v.stats["packets_received"].as_u64(),
        v.stats["packets_lost"].as_i64(),
    ) {
        data.push(("收到 RTP 包", rx.to_string()));
        data.push(("累计丢包", lost.max(0).to_string()));
    }
    let mut list = div().flex().flex_col().p_2().gap_2().text_sm();
    for (k, val) in data {
        list = list.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(div().text_color(rgb(0x667386)).child(k))
                .child(val),
        );
    }
    list
}

impl Render for SessionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let v = self.state.lock().unwrap().clone();
        let watching = self.receives_video(&v);
        let held_login = v.login_transition.as_ref()
            .filter(|held| held.peer == self.peer && v.viewer_target.as_deref() == Some(self.peer.as_str()));
        if watching && v.secure && !self.snapshot.secure {
            self.menu = None;
            self.keyboard_open = false;
        }
        if held_login.is_none() && (!watching || self.snapshot.session != v.session || (!v.secure && !v.waiting_unlock_frame)
            || v.desktop_state == Some(desk_windows::DesktopState::InactiveSession)
            || (v.lock_epoch.is_some() && v.lock_epoch != self.snapshot.lock_epoch)) {
            self.lock_panel.clear(cx, Some(window));
        }
        if self.menu == Some(Menu::Bitrate)
            && self.accepts_input(&v)
            && v.supports_video_limits
            && self.bitrate_slider.read(cx).max_value() as u32 != v.maximum_bitrate_kbps() / 1000
        {
            self.bitrate_slider.update(cx, |s, cx| {
                *s = bitrate_slider(v.video_limits.bitrate_kbps(), v.maximum_bitrate_kbps());
                cx.notify();
            });
        }
        // Keep the picture and menus while waiting for the newly selected display.
        // Drop transient input during that interval, keeping the open page and elapsed time.
        if !self.accepts_input(&v) {
            self.keyboard_open = false;
            self.modifiers.borrow_mut().clear();
        }
        if watching && v.channel {
            self.connected_at.get_or_insert_with(Instant::now);
        }
        self.shown_second = self.connected_at.map_or(0, |t| t.elapsed().as_secs());
        self.snapshot.clone_from(&v);
        let viewport = window.viewport_size();
        let layout = self.menu.map(|m| MenuBounds::at(m, viewport));
        let mut scene = div()
            .relative()
            .flex_1()
            .w_full()
            .min_h_0()
            .overflow_hidden()
            .bg(rgb(0x27313e));
        if let Some(held) = held_login {
            self.surface.hide();
            scene = scene.child(self.lock_panel.handoff_picture(held.picture.image.clone(), window, cx));
        } else if watching && !v.secure && !v.waiting_unlock_frame {
            let surface = self.surface.clone();
            let overlay = (v.show_connection_overlay && v.channel && v.rendered > 0)
                .then(|| super::connection_stats::readout(&v.stats, self.shown_second));
            surface.set_video(
                v.width,
                v.height,
                v.cursor_shape,
                self.menu.is_none() && self.accepts_input(&v),
            );
            scene = scene.child(
                canvas(
                    move |bounds, w, _| {
                        let scale = w.scale_factor();
                        let logical = |n: Pixels| f32::from(n);
                        let to_px = |n: f32| (n * scale).round() as i32;
                        let (x, y, width, height) = (
                            logical(bounds.origin.x),
                            logical(bounds.origin.y),
                            logical(bounds.size.width),
                            logical(bounds.size.height),
                        );
                        let popups = layout.map_or([None, None], |menu| [menu.root, menu.detail]).map(|card| card.map(|rect| {
                            let left = x + width - rect.right - rect.width;
                            let top = y + GAP;
                            (
                                to_px(left),
                                to_px(top),
                                to_px(left + rect.width) - to_px(left),
                                to_px(top + rect.height) - to_px(top),
                            )
                        }));
                        let width = to_px(x + width) - to_px(x);
                        let height = to_px(y + height) - to_px(y);
                        surface.place_with_popups(to_px(x), to_px(y), width, height, popups);
                        surface.connection_overlay(overlay.as_deref(), width, height, scale);
                    },
                    |_, _, _, _| {},
                )
                .size_full(),
            );
        } else if watching && (v.waiting_unlock_frame || v.desktop_state == Some(desk_windows::DesktopState::ProtectedOrUnavailable)) {
            self.surface.hide();
            scene = scene.child(self.lock_panel.last_picture());
        } else if watching && v.secure {
            self.surface.hide();
            scene = scene.child(self.lock_panel.render(&v, &self.tx, self.menu.is_none() && v.channel, window, cx));
        } else {
            self.surface.hide();
            scene = scene.child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .items_center()
                    .justify_center()
                    .text_color(rgb(0xd4dee8))
                    .child(
                        icon(
                            if v.secure {
                                IconName::LockKeyhole
                            } else {
                                IconName::LoaderCircle
                            },
                            24.,
                        )
                        .text_color(rgb(0xd4dee8)),
                    )
                    .child(if v.secure {
                        "被控机已锁定或正在显示 Windows 安全桌面。".to_owned()
                    } else {
                        v.status.clone()
                    }),
            );
        }
        if let (Some(menu), Some(layout)) = (self.menu, layout) {
            let weak = cx.weak_entity();
            scene = scene
                .child(
                    div()
                        .id("dismiss-on-stage")
                        .absolute()
                        .inset_0()
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.menu = None;
                                cx.notify()
                            });
                        }),
                );
            if let Some(root) = layout.root {
                scene = scene.child(menu_card(root).child(self.main_menu(&v, window, cx)));
            }
            if let Some(detail) = layout.detail {
                scene = scene.child(menu_card(detail).child(self.submenu(menu, &v, cx)));
            }
        }
        let weak = cx.weak_entity();
        let shortcut_view = cx.weak_entity();
        div()
            .id("remote-session")
            .track_focus(&self.menu_focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(0xe6eaef))
            .text_color(rgb(0x202b3a))
            .font_family("Microsoft YaHei UI")
            .capture_key_down(move |event, w, cx| {
                let key = &event.keystroke;
                if key.key.eq_ignore_ascii_case("f") && key.modifiers.control && key.modifiers.alt && !key.modifiers.shift && !key.modifiers.platform {
                    if !event.is_held { let _ = shortcut_view.update(cx, |view, cx| view.toggle_fullscreen(w, cx)); }
                    cx.stop_propagation();
                }
            })
            .on_key_down(move |e, _, cx| {
                if e.keystroke.key == "escape" {
                    let _ = weak.update(cx, |s, cx| {
                        if s.menu.take().is_some() {
                            cx.stop_propagation();
                            cx.notify();
                        }
                    });
                }
            })
            .when(!window.is_fullscreen(), |root| root.child(self.toolbar(&v, f32::from(viewport.width) < 730., cx)))
            .child(scene)
            .when(
                self.keyboard_open && self.menu.is_none() && watching && !v.secure,
                |root| root.child(self.keyboard(cx)),
            )
    }
}
