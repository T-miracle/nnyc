# NN远程

<img src="crates/client/assets/app-icon.png" alt="NN远程图标" width="96" />

> **状态：开发中**

NN远程（原 DeskStream）是一个 Rust + GPUI-KIT 的 Windows 电脑远程控制项目。两台电脑登录自建账号服务后，可用 WebRTC 传输音视频、键鼠、文本剪贴板和单个文件。局域网及公网优先尝试 UDP 直连，TURN 中继从低码率起步。

**连接已锁定的电脑。** 两端使用 0.1.32，且被控端选择「完整安装」、开启允许被控后，可直接连接已登录用户的锁屏桌面。NN远程 请求点亮屏幕并显示 Windows 锁屏壁纸，在主控远程窗口按 Enter、手动输入 PIN，Windows 正常验证后恢复同一实体用户的桌面。启用防窥时保持实体屏隐藏。

锁屏采集和手动输入由内置 Rust 服务实现，不安装 TightVNC。0.1.32 已在实体 TMIRACLE 上通过「锁屏直接连接 → 主控手动 PIN → 原会话恢复」实测。首次开机、注销后的无人值守登录及 UAC 操作仍未完成。[原生锁屏验收记录](docs/results/native-console-0.1.32.md)

两端使用 0.1.25 或更高版本时，主控会检查视频帧是否完整、参考帧是否连续。遇到损坏会保留最后一张完整画面，并向被控端请求新的关键帧。

在远程窗口按 **Ctrl+Alt+F** 可进入或退出整个显示器的全屏模式。在「控制中心 → 画质」选择帧率，硬件直连按被控端当前显示模式提供最高 240 fps 档位，默认 60 fps。

## 安装后连接两台电脑

使用一台 Windows 机器搭建双端实验环境时，可查看 [Win11 客机、WSL2 中继及 13 项验收进度](docs/windows-vm-acceptance.md)。0.1.1 在支持的硬件上优先硬编，缺少可用硬件路径时使用真实桌面软件编码。本机设置也可手动选择软件编解码。

1. 按[自建服务说明](deploy/README.md)部署账号、信令和 coturn，使用管理员工具创建账号。
2. 两台 Windows 10/11 x64 电脑分别运行 Windows 安装包。安装包自带 H.264 编解码库；被控端选择 **完整安装**，自动启用服务和内置锁屏组件，主控端可选择 **仅主控**。需要登录前看到设备开机状态时，绑定后在被控端点击 **配置开机状态上报**，按 Windows 提示授权；状态上报不代表已支持首次开机远程登录。
3. 打开 NN远程，填写账号服务的 HTTPS 根地址、用户名、密码和设备名称。在被控机左下角打开 **设置**，点击 **允许本机被控**。主控机从 **我的设备** 选择目标，点击封面上的 **进入桌面**。
4. 远程桌面在独立窗口打开，顶部标签可切换被控机的显示器。右上角 **控制中心** 提供画质、分辨率、声音、防窥、虚拟键盘、文件传输和全屏。关闭远程窗口会结束本次远控，设备主页可继续使用。视频按远端屏幕实际比例映射，文本剪贴板在普通桌面间自动同步。收到的文件位于当前设备配置的 `Received` 子目录。同名文件会自动改名。
5. 完整安装会准备独立的签名虚拟显示器。「设置 → 检测防窥驱动」可查看 Windows 当前识别到的输出。按需开启「连接时防窥」，本地紧急恢复键为 **Ctrl+Alt+Shift+F10**。防窥会话结束时，被控机先确认锁屏，再恢复实体显示器。意外掉线后同一设备有 15 秒重连时间。

普通远控会话默认在关闭窗口或选择 **退出远控** 后保持被控桌面当前状态。两端使用 0.1.20 或以上版本时，可在 **控制中心 → 安全 → 退出远控时锁定被控电脑** 打开或关闭自动锁屏。设置保存在这台被控电脑上，后续连接沿用。

**控制中心 → 画质** 默认选中 30 Mbps。可直接选择预设，也可打开 **自定义码率**，调节滑杆后点击 **应用码率**。两端均为 0.1.15 时可选 1–500 Mbps，步进 1 Mbps。主控按被控设备保存选择。升级前已保存的手动码率会保留，原先的自动设置会使用 30 Mbps。画质菜单也显示被控端确认的上限，使用 OpenH264 软件编码时最高为 288 Mbps。实时传输量随画面内容和可用带宽变化。

远程画面右下角默认显示连接时长、连接方式、显示帧率、视频接收码率、往返延迟、平均帧间隔、视频丢包率和接收分辨率。点击右上角 **控制中心 → 显示连接信息** 即可隐藏或重新显示，选择保存在当前主控的配置中。可以直接点击或拖动面板下方的远程桌面。

两端均为 0.1.17 或以上版本时，切换显示器会复用当前连接、播放器和文件通道。新屏画面显示出来后恢复键鼠输入。与旧版客户端切屏时，应用会重新连接。

设备在线待命时，主控可以提前准备解码器。发起连接后，被控端同时协商 WebRTC 和启动采集编码。如果显卡启动较慢，会用所选屏幕的实时低分辨率画面过渡，主编码器出图后自动交接。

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

开发环境为 Windows x64、Rust MSVC 和 Windows SDK。Windows 媒体进程通过 FFmpeg 使用 NVENC、QSV、AMF 和 OpenH264，接收端使用 D3D11VA 或 FFmpeg 软件解码。画面由 D3D11 交换链显示，声音通过 WASAPI 采集和播放。按[媒体构建说明](crates/media/README.md)准备精简的 H.264 SDK。

在仓库根目录使用 PowerShell 7：

```powershell
. ./crates/media/env.ps1
cargo build --locked --workspace
./scripts/start-local.ps1 -NoBuild
```

最后一条命令启动一个回环账号服务和两个独立的 GPUI 窗口，在 viewer 的设备主页选中 **host** 并点击 **进入桌面**。脚本使用独立身份、合成媒体和隔离键鼠及剪贴板，结束演示不会锁定开发机。两端仍使用真实 ICE、DTLS、音视频编解码和数据通道。普通安装版使用真实 Windows 桌面和系统声音。临时演示配置位于被 Git 忽略的 `.local` 目录。若默认端口被占用，可指定 `-Port 18787`。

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
- [原生媒体管线与测试](crates/media/README.md)介绍 DXGI 抓屏、硬件编解码、WASAPI 和原生视频子窗口。
- [双端集成测试](docs/checks-test-session.md)说明哪些断言使用隔离端点，以及如何重跑。
- [公网部署与 13 项工单验收](docs/cloud-acceptance-2026-11-25.md)列出腾讯云中继的实测帧率、账号和备份验证结果，以及仍需在两台 Windows 电脑上核对的项目。
- [编号画面与键鼠测试窗口](scripts/desktop-probe.ps1)在屏幕上绘制可从接收画面读取的编号，只记录发送给该窗口的 Windows 输入消息。
- [Windows 安装包说明](packaging/README.md)说明打包、运行库、可选服务、检查与卸载。

## 项目结构

| 路径 | 职责 |
| --- | --- |
| `crates/client` | GPUI-KIT 桌面应用、设备身份、媒体子进程管理、画质策略、文件传输和会话状态 |
| `crates/media` | 原生 libwebrtc、桌面控制通道 KCP/RS、H.264 和 Opus、桌面捕获与原生窗口播放 |
| `crates/windows-host` | Windows 服务、交互会话、键鼠、剪贴板、显示拓扑、防窥与恢复看护 |
| `crates/signal` | Rust axum 服务、SQLite、管理员 CLI、设备授权、WebSocket 信令、限时 TURN 凭据 |
| `deploy`、`packaging`、`scripts` | 自建设施、安装包和单机测试入口 |

项目参考 RustDesk 的 Windows 会话和防窥行为，以及 Moonlight 的低延迟播放和输入体验。桌面、协议和会话代码位于本仓库。两个发行包均附带 Rust 依赖清单和许可原文，Windows 安装包另含 FFmpeg、OpenH264 等原生媒体依赖的许可。[依赖与许可生成说明](packaging/RUST-LICENSES.md) · [RustDesk](https://github.com/rustdesk/rustdesk) · [Moonlight Qt](https://github.com/moonlight-stream/moonlight-qt) · [GPUI Kit](https://github.com/longbridge/gpui-kit)
