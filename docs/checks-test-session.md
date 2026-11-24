# 双进程本机会话验收

运行脚本会新建临时账号数据库、独立主机和控制端配置，并将信令监听在 IPv4 回环的临时端口。测试会启动两个真实客户端和两个 GStreamer 子进程。主机使用合成画面和音源，控制端实际解码媒体，键盘与剪贴板落在各自的测试配置中。运行环境为 Windows 10/11 x64、Python 3 和 GStreamer MSVC x64。

```powershell
. ./crates/media/env.ps1
cargo build -p desk-signal -p desk-media -p desk-client -p desk-windows
python scripts/test_session.py --bin-dir target/debug --report target/acceptance/session.json
```

单独构建的信令和媒体程序可通过 `--signal` 与 `--media` 指定。测试会在临时目录里将媒体程序与控制端放在一起。使用发行包测试时可将 `--bin-dir` 指向安装目录。独立 GStreamer SDK 可通过 `--sdk` 指定。脚本成功时清理测试目录，失败时保留临时目录并打印位置、进程最后状态及标准错误末尾。调试时先查看对应进程的 `*.views.jsonl` 和 `*.stderr.log`。

## 2026-11-25 Windows Release 本机结果

| 检查 | 实测结果 |
| --- | --- |
| 设备和授权 | 同账号绑定两个不同设备。主机初始关闭授权，首次连接被拒绝，主机所有者启用后建立连接。 |
| 音视频 | 采样时控制端已解码 1920×1080 的 83 帧，收到 139 个音频缓冲区，ICE 路径为 `lan`。 |
| 输入和剪贴板 | 控制端按键经数据通道送达主机的隔离输入处理器。中文、多行及 emoji 文本在两个方向传输一致。 |
| 同时传文件 | 控制端发出 442,541 字节，主机同时发出 479,405 字节。两个接收文件大小和 SHA-256 均与源文件一致。 |
| 断线与重连 | 实际终止本次测试的信令进程，两端关闭旧媒体会话。重启同一数据库和端口后，客户端自动重新授权，新会话在 5.39 秒时已解码出画面。 |
| 结束与撤销 | 主动结束后两端清空会话并重新连接。另用 32 MiB 文件验证主动取消，从头再次发送后在传输中撤销主机，通道关闭，接收端清理半成品，再次访问被拒绝。 |

本次从同一 Release 目录启动 `desk-client`、`desk-signal` 和 `desk-media`，原始报告见[构建目录运行](results/session-release.json)、[安装包解包运行](results/package-session.json)和[限额中继运行](results/session-relay-release.json)。
这组测量覆盖账号、信令授权、媒体子进程和办公数据的应用链路。本机动态 4K 长测见[媒体实测结果](results/4k-release.json)。跨 NAT、公网延迟和实物显示屏遮蔽仍待测量。

## Windows 本机适配检查

```powershell
cargo test -p desk-windows
cargo test -p desk-windows read_only_display_probe -- --ignored --nocapture
cargo test -p desk-client message_only_video_window
```

当前机器有两块物理显示屏，主屏为 3840×2160，副屏为 1600×2560，各自列出 98 和 106 个模式。实机读取、序列化再重建的双屏配置通过了 Windows 的 `SDC_VALIDATE` 检查。探测时 WTS 报告会话已锁定。沿实际显示适配器查到的驱动包 INF 已通过 Windows 目录签名验证，两块输出均报告 Microsoft Windows Hardware Compatibility Publisher。恢复日志互斥、锁定确认失败、拓扑恢复失败后的重试、显式退出防窥后保留会话锁屏保护、最长 15 秒的重连窗口以及独立看护进程的正常退出和管道断开均有自动化测试。

本机两个原生窗口测试通过。它们向本次测试专属的不可见消息窗口定向发送 Windows 消息，并读取产品视频窗口过程发出的实际应用命令。逐条验证了 Ctrl+Shift+A 的按下与释放顺序、左右 Ctrl/Shift/Alt、主键盘与数字键区 Enter、横向与纵向滚轮、失焦释放、黑边过滤、图像中心坐标以及两个鼠标侧键的释放。被控端另有测试核对五种按钮的按下和释放标志，以及 Windows `INPUT` 结构中的扩展键和释放位。

以下命令供专用 Windows 测试桌面使用。输入探针等待操作者点选测试窗口并核对前台与键盘焦点，随后检查该窗口实际收到 F24 按下与释放。验收以输出 `DELIVERED` 为准，本机探针报告 `SKIPPED`。

剪贴板探针在独立进程内请求专用非交互窗口站。Windows 使用调用者的登录标识为未指定名称的窗口站命名。本机普通账号指定随机名称并要求独占创建时收到 Win32 错误 5（拒绝访问），由系统命名并要求独占创建时收到错误 183（已存在）。只读查询确认原站为可见的 `WinSta0`，系统命名站已存在且不可见。探针在操作剪贴板前退出。原生 Unicode 往返仍需在能独占创建窗口站的测试环境验证。[Microsoft 对 CreateWindowStationW 的说明](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-createwindowstationw)

```powershell
cargo test -p desk-windows owned_window_key_delivery -- --ignored --nocapture
cargo test -p desk-windows native_unicode_in_private_station -- --ignored --nocapture
```

本机没有已启用的间接虚拟显示输出。使用配备独立签名虚拟显示驱动的测试机，验证实体屏黑屏、远端第一帧确认、Ctrl+Alt+Shift+F10、拔线后重连、确认锁定后恢复及杀死主机进程后的独立看护恢复。服务安装、启动后登录、快速用户切换及 UAC 弹窗也应在专用机器上验收。服务启动登录用户的普通权限进程，系统登录、解锁及 UAC 安全桌面的认证由 Windows 处理。[Windows 交互式服务](https://learn.microsoft.com/en-us/windows/win32/services/interactive-services)。



