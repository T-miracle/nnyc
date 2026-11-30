use super::{Desk, btn, label, row};
use crate::{
    network::Device,
    runtime::{Command, View},
};
use gpui_kit::{
    assets::IconName,
    component::{
        Disableable, Icon,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        input::Input,
    },
    prelude::FluentBuilder,
    *,
};
use std::sync::{Arc, LazyLock};

const SIDEBAR: u32 = 0xedf2f6;
const PAGE: u32 = 0xf8fafc;
const INK: u32 = 0x182234;
const MUTED: u32 = 0x617086;
const LINE: u32 = 0xdce3ea;
const BLUE: u32 = 0x3478ee;

#[derive(Clone, PartialEq)]
pub(super) enum HomePage {
    LastDevice,
    Device(String),
    All,
    Settings,
}

fn presence(device: &Device, signaling_online: bool) -> (&'static str, u32) {
    if !signaling_online {
        ("状态待更新", 0x98a6b5)
    } else if device.online {
        if device.kind == "client" {
            ("仅主控", 0x68a5ff)
        } else {
            ("在线", 0x22cc88)
        }
    } else if device.service_online {
        ("等待桌面登录", 0xe4aa45)
    } else {
        ("离线", 0x98a6b5)
    }
}

fn dot(color: u32) -> Div {
    div()
        .size(px(7.))
        .flex_shrink_0()
        .rounded_full()
        .bg(rgb(color))
}

fn icon(name: IconName, size: f32) -> Icon {
    Icon::new(name).size(px(size)).flex_shrink_0()
}

fn initial_device<'a>(view: &'a View, requested: Option<&str>) -> Option<&'a Device> {
    let remote = || view.devices.iter().filter(|d| d.id != view.device);
    requested
        .and_then(|id| remote().find(|d| d.id == id))
        .or_else(|| {
            view.last_controlled
                .as_ref()
                .and_then(|id| remote().find(|d| &d.id == id))
        })
        .or_else(|| remote().find(|d| d.online && d.kind != "client"))
        .or_else(|| remote().next())
}

pub(super) fn brand_header(v: &View) -> Div {
    let brand = div()
        .flex_1()
        .h_full()
        .px_5()
        .flex()
        .items_center()
        .gap_2p5()
        .window_control_area(WindowControlArea::Drag)
        .child(
            div()
                .size(px(29.))
                .rounded_lg()
                .flex()
                .items_center()
                .justify_center()
                .bg(linear_gradient(
                    145.,
                    linear_color_stop(rgb(0x3198ff), 0.),
                    linear_color_stop(rgb(0x335bd9), 1.),
                ))
                .text_color(rgb(0xffffff))
                .child(icon(IconName::ExternalLink, 17.)),
        )
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .child("DeskStream"),
        )
        .when(v.signed && !v.online, |bar| {
            bar.child(label("账号服务连接中"))
        });
    div()
        .h(px(super::home_drag::HEADER_HEIGHT))
        .flex_shrink_0()
        .flex()
        .items_center()
        .bg(rgb(SIDEBAR))
        .text_color(rgb(INK))
        .child(brand)
        .child(super::window_controls())
}

/// The same locally bundled illustration is shared by all device cards.
fn device_cover() -> Arc<Image> {
    static COVER: LazyLock<Arc<Image>> = LazyLock::new(|| {
        Arc::new(Image::from_bytes(
            ImageFormat::Jpeg,
            include_bytes!("../../assets/device-cover.jpg").to_vec(),
        ))
    });
    COVER.clone()
}

fn word(text: impl Into<SharedString>) -> Div {
    div().min_w_0().truncate().child(text.into())
}

fn sidebar_button(id: String, name: String, active: bool, content: Div, cx: &App) -> Button {
    let style = ButtonCustomVariant::new(cx)
        .color(rgb(if active { 0xdfe6ed } else { SIDEBAR }).into())
        .foreground(rgb(INK).into())
        .hover(rgb(0xe1e8ee).into())
        .active(rgb(0xd7e1ed).into());
    Button::new(id)
        .custom(style)
        .rounded(px(5.))
        .px_0()
        .w_full()
        .h(px(43.))
        .accessibility_label(name)
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .w(px(3.))
                        .h(px(18.))
                        .rounded_full()
                        .when(active, |bar| bar.bg(rgb(BLUE))),
                )
                .child(content),
        )
}

fn sidebar_item(name: IconName, title: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .gap_3()
        .child(icon(name, 19.).text_color(rgb(BLUE)))
        .child(word(title))
}

fn device_icon() -> Div {
    div()
        .size(px(24.))
        .rounded_md()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .text_color(rgb(0xffffff))
        .bg(rgb(BLUE))
        .child(icon(IconName::LayoutDashboard, 15.))
}

impl Desk {
    fn navigation(
        &self,
        id: String,
        title: String,
        content: Div,
        page: HomePage,
        active: bool,
        cx: &Context<Self>,
    ) -> Button {
        let weak = cx.weak_entity();
        sidebar_button(id, title, active, content, cx).on_click(move |_, _, cx| {
            let _ = weak.update(cx, |desk, cx| {
                desk.home = page.clone();
                desk.confirm = None;
                cx.notify();
            });
        })
    }

    pub(super) fn devices(&self, v: &View, cx: &Context<Self>) -> Div {
        let selected = match &self.home {
            HomePage::Device(id) => initial_device(v, Some(id)),
            HomePage::LastDevice => initial_device(v, None),
            _ => None,
        };
        let all =
            self.home == HomePage::All || (self.home != HomePage::Settings && selected.is_none());
        let mut devices: Vec<_> = v
            .devices
            .iter()
            .filter(|d| v.signed && d.id != v.device)
            .collect();
        devices.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut list = div()
            .id("device-list")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1();
        for &device in &devices {
            let (_, color) = presence(device, v.online);
            let item = div()
                .flex()
                .items_center()
                .min_w_0()
                .flex_1()
                .gap_2p5()
                .child(dot(color))
                .child(device_icon())
                .child(word(device.name.clone()));
            list = list.child(self.navigation(
                format!("nav-{}", device.id),
                device.name.clone(),
                item,
                HomePage::Device(device.id.clone()),
                selected.is_some_and(|d| d.id == device.id),
                cx,
            ));
        }
        list = list.child(
            self.navigation(
                "all-devices".into(),
                "全部设备".into(),
                sidebar_item(IconName::LayoutDashboard, "全部设备"),
                HomePage::All,
                all,
                cx,
            )
            .disabled(!v.signed),
        );
        let sidebar = div()
            .w(relative(0.245))
            .min_w(px(164.))
            .max_w(px(256.))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(rgb(SIDEBAR))
            .text_color(rgb(INK))
            .child(
                div()
                    .h(px(51.))
                    .px_5()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap_2p5()
                    .child(icon(IconName::PanelLeft, 18.))
                    .child("我的设备"),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .flex()
                    .flex_col()
                    .child(list),
            )
            .child(
                div().border_t_1().border_color(rgb(LINE)).p_2().child(
                    self.navigation(
                        "local-settings".into(),
                        "本机设置".into(),
                        sidebar_item(IconName::Settings, "设置"),
                        HomePage::Settings,
                        self.home == HomePage::Settings,
                        cx,
                    )
                    .disabled(!v.signed),
                ),
            );
        let content = if !v.signed {
            div()
                .w_full()
                .flex()
                .justify_center()
                .pt_6()
                .child(self.login(cx).w_full().max_w(px(440.)))
        } else if self.home == HomePage::Settings {
            self.local_settings(v)
        } else if let Some(device) = selected {
            self.device_detail(v, device, cx)
        } else {
            self.all_devices(&devices, v.online, cx)
        };
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .bg(rgb(SIDEBAR))
            .child(sidebar)
            .child(
                div()
                    .id("device-detail-scroll")
                    .flex_1()
                    .min_w_0()
                    .overflow_y_scroll()
                    .bg(rgb(PAGE))
                    .border_l_1()
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .rounded_tl_lg()
                    .px_6()
                    .py_6()
                    .child(div().w_full().max_w(px(1120.)).mx_auto().child(content)),
            )
    }

    fn all_devices(&self, devices: &[&Device], signaling_online: bool, cx: &Context<Self>) -> Div {
        let query = self.device_query.read(cx).value().trim().to_lowercase();
        let visible: Vec<_> = devices
            .iter()
            .copied()
            .filter(|d| {
                (!self.online_only || (signaling_online && d.online))
                    && d.name.to_lowercase().contains(&query)
            })
            .collect();
        let weak = cx.weak_entity();
        let mut list = div()
            .rounded_lg()
            .bg(rgb(0xffffff))
            .border_1()
            .border_color(rgb(LINE))
            .overflow_hidden();
        for (n, device) in visible.iter().enumerate() {
            let (status, color) = presence(device, signaling_online);
            let peer = device.id.clone();
            let weak = cx.weak_entity();
            list = list.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .py_3()
                    .px_4()
                    .when(n > 0, |r| r.border_t_1().border_color(rgb(LINE)))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(device_icon())
                            .child(word(device.name.clone()))
                            .child(dot(color))
                            .child(label(status)),
                    )
                    .child(
                        Button::new(format!("detail-{peer}"))
                            .ghost()
                            .label("查看设备")
                            .accessibility_label("查看设备")
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |desk, cx| {
                                    desk.home = HomePage::Device(peer.clone());
                                    desk.confirm = None;
                                    cx.notify();
                                });
                            }),
                    ),
            );
        }
        if visible.is_empty() {
            list = list.child(
                div()
                    .p_5()
                    .child(label(if !query.is_empty() || self.online_only {
                        "没有符合条件的设备。可修改搜索词或关闭在线筛选。"
                    } else {
                        "在另一台电脑登录同一账号并开启被控后，即可在这里进入桌面。"
                    })),
            );
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("全部设备"),
            )
            .child(
                row()
                    .child(
                        div()
                            .w(px(215.))
                            .max_w_full()
                            .child(Input::new(&self.device_query).aria_label("搜索设备名称")),
                    )
                    .child(btn("仅看在线", self.online_only, move |_, cx| {
                        let _ = weak.update(cx, |desk, cx| {
                            desk.online_only = !desk.online_only;
                            cx.notify();
                        });
                    }))
                    .child(self.action("刷新", false, || Command::Refresh)),
            )
            .child(list)
    }

    fn device_detail(&self, v: &View, device: &Device, cx: &Context<Self>) -> Div {
        let (status, color) = presence(device, v.online);
        let viewer = self.viewer_target();
        let returning = viewer.as_deref() == Some(device.id.as_str());
        let taken = !returning && (viewer.is_some() || !v.session.is_empty());
        let available =
            returning || (!taken && device.online && device.kind != "client" && v.online);
        let caption = if returning {
            "返回远程桌面"
        } else if available {
            "进入桌面"
        } else if taken {
            "会话进行中"
        } else if !v.online {
            "等待账号服务连接"
        } else if device.kind == "client" {
            "此设备仅用作主控"
        } else if device.service_online {
            "等待 Windows 登录"
        } else {
            "设备离线"
        };

        let start = |files| {
            let weak = cx.weak_entity();
            let peer = device.id.clone();
            move |_: &ClickEvent, w: &mut Window, cx: &mut App| {
                let _ = weak.update(cx, |desk, cx| desk.open_viewer(peer.clone(), files, w, cx));
            }
        };
        let mut hero = div()
            .relative()
            .flex_shrink_0()
            .w_full()
            .aspect_ratio(2.45)
            .min_h(px(176.))
            .max_h(px(380.))
            .overflow_hidden()
            .bg(rgb(0x233c48))
            .child(
                img(device_cover())
                    .absolute()
                    .inset_0()
                    .size_full()
                    .object_fit(ObjectFit::Cover),
            )
            .child(div().absolute().inset_0().bg(linear_gradient(
                180.,
                linear_color_stop(rgba(0x061b2b0c), 0.),
                linear_color_stop(rgba(0x091b28b0), 1.),
            )));
        if available {
            let glass = ButtonCustomVariant::new(cx)
                .color(rgba(0).into())
                .foreground(rgb(0xffffff).into())
                .hover(rgba(0x07182120).into())
                .active(rgba(0x07182140).into());
            hero = hero.child(
                Button::new("enter-desktop")
                    .absolute()
                    .inset_0()
                    .size_full()
                    .custom(glass)
                    .rounded(px(0.))
                    .accessibility_label(format!("连接 {}", device.name))
                    .child(
                        div()
                            .size_full()
                            .flex()
                            .items_end()
                            .justify_center()
                            .pb_6()
                            .child(
                                div()
                                    .flex()
                                    .gap_3()
                                    .items_center()
                                    .text_color(rgb(0xffffff))
                                    .text_xl()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(caption)
                                    .child(icon(IconName::ArrowRight, 24.)),
                            ),
                    )
                    .on_click(start(false)),
            );
        } else {
            hero = hero.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_end()
                    .justify_center()
                    .pb_6()
                    .bg(rgba(0x17212c5c))
                    .text_color(rgb(0xffffff))
                    .text_lg()
                    .child(caption),
            );
        }

        let weak = cx.weak_entity();
        let peer = device.id.clone();
        let confirm = self.confirm.as_ref() == Some(&device.id);
        let files = Button::new("device-files")
            .ghost()
            .h(px(42.))
            .label("文件传输")
            .icon(IconName::FolderOpen)
            .accessibility_label(format!("向 {} 传输文件", device.name))
            .disabled(!available)
            .on_click(start(true));
        let tx = self.tx.clone();
        let refresh = Button::new("device-refresh")
            .ghost()
            .h(px(42.))
            .icon(IconName::RefreshCw)
            .label("刷新")
            .on_click(move |_, _, _| {
                let _ = tx.send(Command::Refresh);
            });
        let manage = Button::new("device-manage")
            .ghost()
            .h(px(42.))
            .icon(IconName::Settings2)
            .label("撤销设备")
            .on_click(move |_, _, cx| {
                let _ = weak.update(cx, |s, cx| {
                    s.confirm = Some(peer.clone());
                    cx.notify();
                });
            });
        let mut pane = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .flex_shrink_0()
                            .gap_1p5()
                            .rounded_full()
                            .px_2p5()
                            .py_1()
                            .bg(rgb(0x17262e))
                            .text_color(rgb(0xffffff))
                            .text_xs()
                            .child(dot(color))
                            .child(status),
                    )
                    .child(
                        word(device.name.clone())
                            .text_2xl()
                            .font_weight(FontWeight::BOLD),
                    ),
            )
            .child(
                div()
                    .rounded_lg()
                    .overflow_hidden()
                    .border_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(0xffffff))
                    .child(hero)
                    .child(
                        div()
                            .px_1()
                            .py_1()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .justify_around()
                            .child(files)
                            .child(divider())
                            .child(refresh)
                            .child(divider())
                            .child(manage),
                    ),
            );
        if confirm {
            let weak = cx.weak_entity();
            let peer = device.id.clone();
            pane = pane.child(
                row()
                    .p_3()
                    .bg(rgb(0xfff4e5))
                    .rounded_md()
                    .child(label("撤销后，该电脑需要重新绑定。"))
                    .child(btn("取消", false, move |_, cx| {
                        let _ = weak.update(cx, |s, cx| {
                            s.confirm = None;
                            cx.notify();
                        });
                    }))
                    .child(self.action("确认撤销", false, move || Command::Revoke {
                        id: peer.clone(),
                    })),
            );
        }
        pane.child(
            div()
                .mt_1()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child("连接偏好"),
        )
        .child(
            row()
                .gap_5()
                .text_sm()
                .text_color(rgb(MUTED))
                .child(
                    row()
                        .gap_2()
                        .child(icon(IconName::Network, 16.))
                        .child(if v.relay {
                            "仅用 TURN 中继"
                        } else {
                            "优先直连"
                        }),
                )
                .child(
                    row()
                        .gap_2()
                        .child(icon(IconName::Cpu, 16.))
                        .child(if v.force_software {
                            "强制软件编解码"
                        } else {
                            "自动选择编解码"
                        }),
                ),
        )
    }
}

fn divider() -> Div {
    div().w(px(1.)).h(px(17.)).bg(rgb(LINE))
}

#[cfg(test)]
mod tests {
    use super::{Device, View, initial_device, presence};

    #[test]
    fn a_cached_online_record_waits_for_signaling_before_showing_online() {
        let device = Device {
            id: "pc".into(),
            name: "Office".into(),
            online: true,
            service_online: true,
            kind: "both".into(),
        };
        assert_eq!(presence(&device, false).0, "状态待更新");
        assert_eq!(presence(&device, true).0, "在线");
    }

    #[test]
    fn selects_only_listed_remote_devices_and_honors_the_last_connection() {
        let make = |name: &str, online| Device {
            id: name.into(),
            name: name.into(),
            online,
            service_online: false,
            kind: "both".into(),
        };
        let mut v = View {
            device: "this".into(),
            devices: vec![make("this", true), make("old", false), make("gaming", true)],
            ..Default::default()
        };
        assert_eq!(initial_device(&v, None).unwrap().id, "gaming");
        v.last_controlled = Some("old".into());
        assert_eq!(initial_device(&v, None).unwrap().id, "old");
        assert_eq!(initial_device(&v, Some("gaming")).unwrap().id, "gaming");
        v.devices.retain(|d| d.id != "old");
        assert_eq!(initial_device(&v, Some("old")).unwrap().id, "gaming");
        v.devices.retain(|d| d.id == "this");
        assert!(initial_device(&v, None).is_none());
    }
}
