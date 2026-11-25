# DeskStream

DeskStream 是一个 Rust + GPUI-KIT 的 Windows 电脑远程控制项目。两台电脑登录自建账号服务后，可用 WebRTC 传输音视频、键鼠、文本剪贴板和单个文件。局域网及公网优先尝试 UDP 直连，选中 TURN 中继时自动切为低码率。

**本版可控制已登录、已解锁的 Windows 桌面。** 可选服务能在开机后上报机器状态，并在用户登录后启动代理。锁屏或出现 UAC 安全桌面时，应用遮住远端画面并暂停远程输入、文件和剪贴板。用户在本机返回普通桌面后才能继续操作。物理防窥需要另外安装兼容的签名虚拟显示驱动。各项实测结果见[验收记录](docs/acceptance.md)。

## 安装后连接两台电脑

使用一台 Windows 机器搭建双端实验环境时，可查看 [Win11 客机、WSL2 中继及 13 项验收进度](docs/windows-vm-acceptance.md)。0.1.1 在支持的硬件上优先硬编，缺少可用硬件路径时使用真实桌面软件编码。本机设置也可手动选择软件编解码。

1. 按[自建服务说明](deploy/README.md)部署账号、信令和 coturn，使用管理员工具创建账号。
2. 两台 Windows 10/11 x64 电脑分别运行 Windows 安装包。安装包自带 GStreamer 运行库。需要随 Windows 用户登录自动上线时，在被控端安装步骤中选中可选服务。需要登录前看到设备开机状态时，绑定后在被控端点击 **配置开机状态上报**，按 Windows 提示授权。
3. 打开 DeskStream，填写账号服务的 HTTPS 根地址、用户名、密码和设备名称。在被控机点击 **允许本机被控**。主控机从“我的设备”选择目标并连接。
4. 会话工具栏提供全屏、鼠标、虚拟键盘、声音、文件发送及显示设置。视频区域按远端屏幕实际比例映射；文本剪贴板在普通桌面间自动同步。收到的文件位于当前设备配置的 `Received` 子目录。同名文件会自动改名。
5. 将“连接时防窥”设为开启前，先在被控机安装并启用签名虚拟显示器，点击 **检测防窥驱动** 核对结果。防窥启用时会检查全部活动输出，本地紧急恢复键是 **Ctrl + Alt + Shift + F10**。主动结束时被控机会锁屏。意外掉线后同一设备有 15 秒重连时间，再由主机锁屏并恢复物理显示布局。

切换显示器或会话中切换防窥时，应用会短暂断开，重新授权并创建新的播放器。主控确认收到新画面后才能输入。切换会停止正在进行的文件传输，连接恢复后可重新选择文件。

默认设备配置位于 `%LOCALAPPDATA%\DeskStream`，账号令牌和设备凭据使用当前 Windows 用户的 DPAPI 加密。设备所有者可以在应用内撤销自己账号下的设备，服务端管理员也可以通过命令行撤销。每台设备同一时间接受一个会话。

## 一次连接经过哪些组件

```mermaid
flowchart LR
    H["被控 Windows<br/>桌面代理、DXGI、WASAPI、H.264 编码"]
    V["主控 Windows<br/>GPUI、D3D11 解码、键鼠输入"]
    S["Linux 账号与信令服务<br/>设备授权、ICE 配置、SQLite"]
    T["coturn 中继"]
    W["可选 Windows 服务"]
    W -->|"登录后启动代理"| H
    W -->|"开机状态心跳"| S
    H <-->|"HTTPS / WSS"| S
    V <-->|"HTTPS / WSS"| S
    H <-->|"WebRTC 直连：视频、声音、键鼠、剪贴板、文件"| V
    H <-->|"直连失败"| T
    T <--> V
```

## 在一台开发机上运行

开发环境为 Windows x64、Rust MSVC、Visual Studio C++ 工具、Windows SDK、CMake、pkg-config 和 GStreamer MSVC x64 SDK。媒体组件需 GStreamer WebRTC、D3D11、H.264 编解码器、Opus、WASAPI 和 libnice 插件。当前开发验证使用 Rust 1.98.1 和 GStreamer 1.28.9。[GStreamer 安装说明](https://gstreamer.freedesktop.org/documentation/installing/on-windows.html)

在仓库根目录使用 PowerShell 7：

```powershell
. ./crates/media/env.ps1 -Sdk 'C:\gstreamer\1.0\msvc_x86_64'
cargo build --locked --workspace
./scripts/start-local.ps1 -NoBuild
```

最后一条命令启动一个回环账号服务和两个独立的 GPUI 窗口，在 viewer 窗口点击 **连接 host**。脚本使用独立身份、合成媒体和隔离键鼠及剪贴板，结束演示不会锁定开发机。两端仍使用真实 ICE、DTLS、音视频编解码和数据通道。普通安装版使用真实 Windows 桌面和系统声音。临时演示配置位于被 Git 忽略的 `.local` 目录。若默认端口被占用，可指定 `-Port 18787`。

## 构建、测试与打包

```powershell
. ./crates/media/env.ps1
cargo test --locked --workspace
cargo build --release --locked --workspace
./scripts/test-ui.ps1 -BinDir target/release
./scripts/start-local.ps1 -NoBuild -Release -SmokeTest -Port 18787
python scripts/test_session.py --bin-dir target/release --report target/acceptance/session.json
./packaging/build.ps1 -Release
```

- [完整规格](.scratch/windows-remote/spec.md)和[13 张本地工单](.scratch/windows-remote/issues/)记录开发范围及进度。
- [真实媒体管线和 GStreamer 测试](crates/media/README.md)介绍 DXGI 抓屏、硬件编解码、WASAPI 和原生视频子窗口。
- [双端集成测试](docs/checks-test-session.md)说明哪些断言使用隔离端点，以及如何重跑。
- [公网部署与 13 项工单验收](docs/cloud-acceptance-2026-11-25.md)列出腾讯云中继的实测帧率、账号和备份验证结果，以及仍需在两台 Windows 电脑上核对的项目。
- [编号画面与键鼠测试窗口](scripts/desktop-probe.ps1)在屏幕上绘制可从接收画面读取的编号，只记录发送给该窗口的 Windows 输入消息。
- [Windows 安装包说明](packaging/README.md)说明打包、运行库、可选服务、检查与卸载。

## 项目结构

| 路径 | 职责 |
| --- | --- |
| `crates/client` | GPUI-KIT 桌面应用、设备身份、媒体子进程管理、画质策略、文件传输和会话状态 |
| `crates/media` | GStreamer WebRTC、H.264 编解码、Opus、桌面捕获、原生窗口播放、ICE 与统计 |
| `crates/windows-host` | Windows 服务、交互会话、键鼠、剪贴板、显示拓扑、防窥与恢复看护 |
| `crates/signal` | Rust axum 服务、SQLite、管理员 CLI、设备授权、WebSocket 信令、限时 TURN 凭据 |
| `deploy`、`packaging`、`scripts` | 自建设施、安装包和单机测试入口 |

项目参考 RustDesk 的 Windows 会话和防窥行为，以及 Moonlight 的低延迟播放和输入体验。桌面、协议和会话代码位于本仓库。两个发行包均附带 Rust 依赖清单和许可原文，Windows 安装包另含 GStreamer 运行库的许可。[依赖与许可生成说明](packaging/RUST-LICENSES.md) · [RustDesk](https://github.com/rustdesk/rustdesk) · [Moonlight Qt](https://github.com/moonlight-stream/moonlight-qt) · [GPUI Kit](https://github.com/longbridge/gpui-kit)
