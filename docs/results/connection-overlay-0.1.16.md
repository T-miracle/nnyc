# DeskStream 0.1.16 连接信息面板验收

2026-11-28 先使用独立的 Windows 测试身份、动态画面和真实 WebRTC 连接验证正式远程窗口、解码播放组件和控制中心，随后在本机安装新版并连接笔记本 TMIRACLE 实测。

## 主控与笔记本实测

本机通过正式安装包从 0.1.13 升至 0.1.16，安装器退出码为 0。已将安装后的客户端、媒体组件和服务程序与发布文件逐一比对 SHA-256。原有 Windows 服务正常运行。主控通过已有的云账号身份连接 TMIRACLE，本次会话的主控和对端设备标识均与前次笔记本实测一致。笔记本使用 Intel QSV 编码，主控使用 D3D11VA 解码。

| 在显示屏 1 的操作 | 实际看到的结果 |
| --- | --- |
| 打开右上角控制中心 | 「显示连接信息」已勾选。会话计时 00:00:41，面板显示 UDP 直连、18 fps、6.6 Mbps、RTT 3 ms、帧间隔 56 ms、丢包 0.0%、1920 × 1080。 |
| 取消「显示连接信息」 | 菜单的勾选和右下角面板一同消失，原位置露出笔记本桌面和任务栏时钟。 |
| 再次勾选 | 同一会话恢复面板。计时 00:01:03，接收码率 4.3 Mbps，RTT 2 ms。收起控制中心后面板继续更新，最终保留在显示状态。 |

三列依次取自开启、关闭、重新开启时的真实窗口，上排为控制中心开关，下排为远程窗口右下角。 [实机局部截图](../../dist/connection-overlay/physical/tmiracle-connection-toggle.png)

本机原始接收端记录位于 `%LOCALAPPDATA%\DeskStream-Diagnostics\viewer-overlay016-physical-20261128-145433.jsonl`。从接受连接到首帧约 8.49 秒，整个切换过程使用同一个 WebRTC 会话。

## 画面与操作

| 项目 | 观察结果 |
| --- | --- |
| 初次连接 | 首帧到达后，视频区域右下角出现深色半透明面板。会话计时递增，画面更新时可读到接收帧率、视频码率、RTT、平均帧间隔、视频丢包率和分辨率。 |
| 普通窗口与全屏 | 分别捕获播放窗口并检查面板的位置、背景和文字像素。两种模式下，对面板中心做 Windows 鼠标命中测试都返回下方的视频输入窗口。 |
| 控制中心 | 从右上角「控制中心 → 显示连接信息」关闭面板，播放继续。退出再重连后，视频恢复时面板保持隐藏。设置持久化测试另核对了既有配置的默认值和重新载入后的选择。 |

[面板截图](../../dist/connection-overlay/ui/connection-overlay.png) · [控制中心截图](../../dist/connection-overlay/ui/connection-overlay-control.png) · [隐藏后的画面](../../dist/connection-overlay/ui/connection-overlay-hidden.png) · [窗口测试记录](../../dist/connection-overlay/ui/verification.json)

## 直连与中继

| 连接 | 接收端采样 |
| --- | --- |
| 0.1.16 主控连 0.1.13 被控端 | UDP 直连，1920 × 1080，59 fps，10.0 Mbps，RTT 30 ms，该采样间隔丢包 0.0%。 |
| 两端 0.1.16，强制经 WSL2 Ubuntu 中的 coturn | TCP 接入 TURN，1280 × 720，2.8 Mbps，RTT 30 ms，该采样间隔丢包 0.0%。 |

码率来自主控实际收到的视频 RTP 字节增量，丢包率来自相邻采样的包计数，平均帧间隔由接收端显示帧率换算。缺少有效采样的项目显示「—」。以上是链路建立后单个采样间隔的读数。 [直连样本](../../dist/connection-overlay/verification/older-host-direct.json) · [中继样本](../../dist/connection-overlay/verification/turn.json)

Rust 工作区 Release 测试 102 项通过，11 项默认忽略。安装包已核对 SHA-256、内含二进制、运行时依赖、许可清单和离线 H.264 硬解码。 [Windows x64 安装包](../../dist/connection-overlay/DeskStream-0.1.16-windows-x64.exe) · [SHA-256 文件](../../dist/connection-overlay/DeskStream-0.1.16-windows-x64.exe.sha256)
