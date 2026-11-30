# UU 远程 Windows 桌面端分析

分析对象为本机安装目录中的 Windows x64 版本 `4.48.4.6020`。使用 REA 6.10.1 的 `inspect-pe-imports` 读取四个 PE 文件的普通导入表和延迟加载导入表。设备选择和进入桌面的交互另与网易官方 PC 操作截图核对。[REA](https://github.com/morluto/rea) · [网易官方 PC 操作指南](https://uuyc.163.com/help/20241203/40220_1197651.html)

| 组件 | 可复核的观察 | 能支持的结论 |
| --- | --- | --- |
| `GameViewer.exe` | 导入 `Qt5Widgets.dll`、`Qt5Gui.dll`，从 `streamer.dll` 导入 `ExchangeControllerInterface` | 主控端有 Qt 界面，通过独立模块的入口接入串流 |
| `GameViewerServer.exe` | 从同一个 `streamer.dll` 导入 `ExchangeControlledInterface` | 被控端使用另一个入口访问串流模块 |
| `streamer.dll` | 导入 `CreateDXGIFactory1` 和 `D3D11CreateDevice` | 模块具备访问 DXGI 和 D3D11 的能力 |
| `StreamerCodecDetector.exe` | 同样导入上述两个图形 API | 发行包提供单独的编解码检测程序，其检测结果和选路规则需运行时证据确认 |
| `client_ui::video_ui::NewMenuMethodObject` | Qt 元对象表将 `changeScreenResolution`、`changeVideoQuality`、`changeFrameRate` 登记为独立方法 | 桌面客户端分别处理分辨率、画质和帧率操作 |
| `uuyc-cli.exe --help` | 帮助公开 `--set-bitrate-limit`，单位为 Mbps | 用户可单独设置码率上限。检查时只读取帮助 |
| 文件传输窗口 | `client_ui::file_transfer::TransferListMainWindow` 登记 `sendTransferFinished`，`FileTransferContentWindow` 登记 `onTransferFinished` | 客户端有独立的传输列表和完成通知 |

随包的 `streamer-config.json` 包含按平台、角色和显卡条件关闭 H.265 的配置。DeskStream 当前使用 H.264，保留自己的设备探测逻辑。静态导入表不能确定 UU 在某次会话中选用了哪个编码器、拥塞控制算法或码率。

在网易公开的 PC 操作截图里，设备列表与所选设备的详情同时可见，在线设备的主要操作是「进入桌面」。本次在 DeskStream 的 GPUI 客户端中独立实现这个流程，并增加已确认连接设备的记忆、按设备保存画质上限，以及基于自身实际会话统计的连接详情。

复核时可在本机指定安装目录运行以下命令。主程序大于 REA 默认的 64 MiB 读取限额。

```powershell
rea inspect-pe-imports "$uuDir/GameViewer.exe" --max-file-bytes 100000000 --json
rea inspect-pe-imports "$uuDir/GameViewerServer.exe" --json
rea inspect-pe-imports "$uuDir/streamer.dll" --json
rea inspect-pe-imports "$uuDir/StreamerCodecDetector.exe" --json
```

本次主程序 SHA-256 为 `bee7aca7100107824fd5344b75c41a83b09f546ac13f2633f61dc566a8755139`，串流模块 SHA-256 为 `3d36dafbdd9840defd23e2e465bf6acee1882f8f5307e462ac04cd83c1c5056c`。

## UU 4.49.0.6162 与 DeskStream 0.1.8 的网络实现

本机该版本的 streamer.dll SHA-256 为 2e793251e2a0a414c4b69c707deeeb91d0a6ac0d97d73954bf1b38860368e8fa。随附许可证列出 Google WebRTC。DLL 中可找到 PeerConnection::AddTrack、GoogCcNetworkController、DcKcpTransport、KcpRsFecWorker 和 x-uuremote-mix-kcp。它们证明发行物包含这些组件。单次连接是否启用、私有封包和冗余调整规则还需要协议文档或运行时证据。

DeskStream 0.1.8 以一个原生 PeerConnection 承载音视频和控制数据。两端通过自己的 SDP 属性协商 KCP 和 Reed–Solomon，校验冗余和拥塞配置由本项目选定。协议只用于 DeskStream 对端。Windows 本地采集、硬编解码和渲染继续使用原设备模块。

## 在 DeskStream 中落地的交互

网易的会话截图将显示、画质、声音等选项放在右上角控制中心，文件功能页展示了双向传输与拖入文件。DeskStream 按这些操作流程实现自己的 GPUI 界面，当时的版本使用 Rust 客户端、H.264 编解码和两种可选网络后端。对 UU 的静态分析没有得到可复用的私有串流库、码控算法或端到端性能数据。[网易会话指南](https://uuyc.163.com/help/20241203/40220_1197651.html) · [网易文件传输](https://uuyc.163.com/features/file/index.html)

| 流程 | DeskStream 的实际行为 |
| --- | --- |
| 找设备 | 侧栏按名称搜索，全部设备可筛选在线。详情页可进入桌面或文件传输，记住上一个成功连接的设备。设备封面取自主控机壁纸，不能用来判断远端桌面内容。 |
| 串流时操作 | 右上「控制中心」可收起，展开后给视频保留独立区域。可切换全屏、静音、虚拟键盘、远端显示器和显示模式，也可打开文件面板。 |
| 调节画质 | 画质档位限制分辨率。采集帧率默认 60 fps，在被控显示器当前分辨率支持的范围内可选 30、60、90、120 fps，编码码率可选 2、5、10、20 Mbps 或自动。主控端保存每台设备的设置，被控端回传编码侧生效上限。自适应、软件编码或中继仍可降低上限。状态栏统计的实际传输流量与视频编码目标分别计量。 |
| 判断卡顿 | 显示实际帧率、吞吐、视频 RTP 抖动、丢包、解码管线耗时和往返延迟。ICE 缺少有效 RTT 时使用控制通道探测。解码耗时按同一帧的 PTS 匹配解码器输入和输出，包含其内部等待。 |
| 传文件 | 在已授权会话中双向传文件。可在 Windows 文件选择器多选或拖入普通文件，查看收发进度、排队项、最近完成项，取消传输并打开本机接收目录。当前版本不支持远端目录浏览、文件夹传输和断点续传。 |

## Windows 实测

- 两个独立配置目录的客户端经本机信令和 WebRTC 连接。在 720p 档位请求 15 fps、2 Mbps，检查实际采集协商值、H.264 编码器属性与主控端帧率。分别验证切换显示器后恢复画面、重连后恢复上限、双向剪贴板和文件、传输撤销及设备撤权。安装包也使用提取后的二进制和自带的运行库跑同一组会话用例。
- 针对慢显示端，解码后只保留最新一帧待绘制。慢渲染夹具用 60 fps 测试源和每帧 40 ms 的模拟绘制，对比默认 FIFO 与单帧队列。检查已显示画面的年龄和被丢弃的过时帧。结果仅代表该压力条件。
- Windows 上 GPUI 的顶层 DirectComposition 视觉层会遮住视频子窗口，接收帧数仍然增长。客户端改用 GPUI 自带的 HWND 交换链。图形验收用 Windows Graphics Capture 读取正在运行的主控窗口，检查控制中心打开时视频区域里确实出现测试图像。文件用例通过真正的 Windows 多选对话框发送两个文件并校验接收端 SHA-256。

```powershell
./scripts/start-local.ps1 -SmokeTest -CheckVisibleVideo -CheckFilePicker -NoBuild `
    -BinaryDir target/native-desktop/release -SignalPath target/release/desk-signal.exe
python scripts/test_session.py --bin-dir target/native-desktop/release --signal target/release/desk-signal.exe --check-session-center --check-device-quality
```

2026-11-25 在同一台 Windows 机器上依次运行两种后端，使用相同的 720p30 测试源、`nvd3d11h264enc`、`d3d11h264dec` 和无窗口接收器。取首帧后约 10 秒的数据，各秒解码器进出缓冲区耗时取均值。

| 后端 | 接收端平均帧率 | 解码器进出平均间隔 |
| --- | ---: | ---: |
| GStreamer | 29.97 fps | 0.14 ms |
| 原生 libwebrtc | 29.91 fps | 33.16 ms |

帧率相近，原生路径在这个条件下多等待约一帧。这个计时点位于 GStreamer 元素的输入、输出端，GPU 可以异步执行。单独的慢渲染夹具中，普通 FIFO 绘制 45 帧，画面年龄 P95 为 1335 ms；保留最新待绘制帧时绘制 17 帧，P95 为 79 ms。这个结果量化了消费速度不足时，跳过过时画面对等待时间的影响。

图形测试使用本机合成信号，无需真实远端电脑。上述验收未测量两台物理电脑上从鼠标输入到显示器出光的时间，也没有对 UU 做同条件基准测试。

## 2026-11-28 实体笔记本锁屏对照

本机安装的网易 UU 远程主程序为 4.49.0.6162。在正式客户端选中在线的「笔记本」，点击「进入桌面」后，客户端打开标题为「笔记本」的会话窗口。网易公开的 PC 指南能核对这个入口，Windows 锁屏采集的内部实现未公开确认。当时实测的 DeskStream 0.1.24 通过已配对的 TightVNC 组件呈现 Windows 登录页，屏幕读取和输入坐标使用同一套显示边界。0.1.29 已移除该组件，原生登录页与 PIN 解锁的当前进度见[工单 07 验收记录](acceptance.md)。[网易 UU 远程 PC 操作指南](https://uuyc.163.com/help/20241203/40220_1197651.html) · [DeskStream 0.1.24 实机记录](results/lock-console-0.1.18.md)
