# DeskStream 0.1.0 验收记录

0.1.1 的新增实测、虚拟机准备情况和工单状态见[双端验收表](windows-vm-acceptance.md)。

2026-11-25，在同一台 Windows x64 电脑上运行独立主控和被控进程。开发机配有 RTX 5080、3840×2160 主屏、1600×2560 副屏和 WSL2 Ubuntu。下表区分实际链路、隔离测试和仍待验证的场景。

**交付边界**　安装版可以控制已登录、已解锁的 Windows 用户桌面。首次 Windows 登录、锁屏解锁及 UAC 安全桌面的远程操作仍缺少实现。开机状态上报只表明服务可以联系账号服务器。目前也没有可用于最终验收的活动虚拟显示器和两条独立公网线路。

| 工单 | 已验证的事实 | 尚待验收 |
| --- | --- | --- |
| 01 双端启动 | 一个脚本启动真实账号服务和两个 GPUI 窗口，设备凭据、接收目录独立；UI Automation 从设备页进入会话再结束 | 新装系统首次启动 |
| 02 账户与授权 | 管理员建号、重置密码、同账号绑定、跨账号拒绝、一次性 WebSocket 票据、撤销已连接设备。撤销后重新拨号被拒绝 | 实际外网域名与证书 |
| 03 屏幕与播放 | 独立测试了真实桌面抓屏、编码、传输、解码，以及动态 4K 长时渲染；控制端使用 GPUI HWND 下的 D3D11 播放窗口 | 登录桌面可见时的编号逐帧比对；异机性能 |
| 04 键鼠 | 运行产品实际窗口过程，通过 Windows 消息核对 Ctrl+Shift+A 顺序、数字区 Enter、左右修饰键、横纵滚轮、侧键释放和黑边坐标。控制回传通过隔离输入端校验 | 操作系统焦点探针本次未取得前台。拖拽、指针形状、多 DPI 落点及真正投递到被控前台应用的输入待验 |
| 05 音频 | 向独立虚拟音频设备播放 733 Hz 测试音，WASAPI 回录经 Opus 到达控制端；验证静音期间非静音计数停止、恢复后继续，以及断线重连 | 异机扬声器听感及音画同步 |
| 06 剪贴板 | 实际数据通道双向复制中文、多行及 emoji，测试大文本分片。同机两个端点独立存储测试文本 | 两台电脑的系统剪贴板之间实操；普通用户原生隔离探针结果见下文 |
| 07 服务与安全桌面 | 可选 Windows 服务、受限的开机状态凭据、登录用户代理已接入。回环服务验证了上报内容、拒绝重定向和凭据不能控制设备。WTS 实际返回锁定 | **功能缺口**：远程首次登录、解锁和 UAC 操作。服务开机、快速用户切换仍需安装环境 |
| 08 屏幕与分辨率 | 枚举出两屏分别 98 和 106 个模式；运行中切换到竖屏，1600×2560 等比编码为 674×1080，约 59.64 fps。双屏恢复配置通过 Windows 的 SDC_VALIDATE | 真正改变桌面模式、结束后显示器恢复及点选精度 |
| 09 防窥和自动锁屏 | 单测和独立看护测试覆盖确认锁定再恢复、异常退出、设备拔除降级、恢复失败重试、15 秒重连上限及退出防窥。切换显示输出使用新授权、独立 WebRTC 连接和从零开始的渲染计数。实机只读驱动检测正确报告当前没有可用虚拟屏 | 装有受支持的签名虚拟屏时现场确认所有实体屏遮蔽、远端能看、热键取回，结束及崩溃期间没有暴露桌面 |
| 10 直连与中继 | 从实际选中候选对识别回环直连、强制 TURN 和过滤直连候选后的中继回退；用 WSL coturn 验证限额、分配和释放，实测低档 | 跨 NAT 成功率、双向公网 RTT、丢包和吞吐 |
| 11 文件 | 两方向同时收发 442,541 / 479,405 字节，分别核对 SHA-256；撤销进行中的 32 MiB 文件时清理了半成品。验证同名改名及主动取消；信令断线后重新发送同一个 6,291,487 字节文件，哈希一致 | 真实弱网同时传文件时的键鼠 P95 |
| 12 安装和部署 | Release 安装器解包比对三款已编译程序；私有 GStreamer 下运行安装载荷，通过登录窗口和双端集成测试；Linux 管理员程序支持备份与恢复 | 干净 Windows 虚拟机上的实际安装、服务注册、升级和卸载；实际公网签发 TLS |
| 13 整体流程 | 两套设备身份走通授权、视频、音频、控制回传、文件、剪贴板、重连、撤销。正常 GPUI 工具栏可打开虚拟键盘和画质设置 | 07 的实现缺口及以上需要物理设备、专用 Windows 和跨网环境的项目 |

## 性能和恢复实测

| 环境 | 输入与测量位置 | 观测结果 |
| --- | --- | --- |
| 双 Windows 媒体进程，本机直连 | 真实 4K 桌面抓屏，经 NVENC、WebRTC 和硬件解码，到原生视频窗口 | 短测约 60.57 fps，观察到 420 个呈现帧 |
| 双 Windows 媒体进程，本机直连 | GPU 生成的全帧动态图案，3840×2160，H.264 硬编硬解；用视频接收端实际呈现计数差和单调时钟计时 | 最终 Release 连续 600.375 秒，平均 59.999 fps（约 60.00），终点累计 36,106 个呈现帧。接收 2,696,598 个 RTP 包，报告丢失 0。末次采样约 39.03 Mbps。开发构建也独立完成了 600.516 秒长测 |
| 两端经真实 WSL coturn | TURN/TCP，每个分配每方向限 375,000 B/s，总额度每方向 750,000 B/s。软件自适应选用 720p30、2.5 Mbps 视频档 | 约 5.03 秒测得实际 25.6 fps，接收约 2.68 Mbps，报告丢包 76；一次 RTT 采样达到 1547 ms。低档已生效，该次测试没有达到流畅 30 fps |
| Release 双端经限额 TURN 同时收发文件 | 20 次交替的鼠标移动、滚轮，从控制端命令发出到被控端隔离输入处理器确认。包含状态轮询 | P95 为 11.57 ms，两方向文件 SHA-256 均正确。此指标只覆盖控制消息交付 |
| Release 客户端、临时数据库、信令进程真实重启 | 从中断到同一对端在新授权会话中再次解码画面 | 构建目录直连 5.39 秒、中继 6.23 秒；安装载荷直连 5.25 秒 |

公网门槛仍为可用视频带宽 ≥100 Mbps、RTT ≤40 ms、丢包 ≤0.1% 时，动态 4K 运行 10 分钟、平均实际显示 ≥58 fps、按键到看到画面 P95 ≤180 ms。表中的本地吞吐、RTT 和重连时间均无法替代这项测量。建议在两台机器上用同步外部录像同时记录按键和控制端屏幕。

## 测试入口

Windows 工作区全功能测试通过 39 项，默认跳过 3 个需现场条件的探针。另跑了只读显示拓扑探针；需要实际前台或独占窗口站的输入、剪贴板探针结果见下文。源码通过格式和严格 Clippy 检查。Linux 服务端另通过 6 项集成测试。

从仓库根目录运行。Release 应用的两窗口测试操作真实 GPUI 控件。双进程集成测试隔离本机键鼠、剪贴板、物理锁屏和输出切换；媒体测试可显式选择真实桌面与音频设备。

```powershell
. ./crates/media/env.ps1
cargo fmt --all --check
cargo test --workspace --all-features --locked
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo build --workspace --release --locked
./scripts/test-ui.ps1 -BinDir target/release
./scripts/start-local.ps1 -NoBuild -Release -SmokeTest -Port 18787
python scripts/test_session.py --bin-dir target/release --report target/acceptance/session-release.json
python scripts/test_relay.py --distro Ubuntu --bin-dir target/release
python crates/media/tests/loopback.py target/release/desk-media.exe --capture --preview --profile high
python crates/media/tests/loopback.py target/release/desk-media.exe --preview --profile high --seconds 600
./scripts/desktop-probe.ps1 -Monitor 0 -Seconds 90
```

中继脚本需要 WSL 内可执行的 coturn。它启动带随机凭据的临时服务，约束每端额度，在测试结束时关闭服务。

桌面探针在自己的窗口里每 250 毫秒绘制新编号和光学标记。输入日志保留 Windows 消息、客户区坐标、时间和当时的编号。当前锁定的 Windows 会话中，探针持续记录绘制，但接收端在 2,110 个已解码帧里识别到 0 个窗口编号。另用已知图案经过实际 NVENC、RTP、D3D11 解码，读取出 17、293、4096、65530 四个正确编号。前台实测仍开放。单机双端共享系统剪贴板，原生探针尝试独占创建窗口站，分别返回 Win32 错误 5 和 183，在打开剪贴板前退出。[双端与 Windows 检查](checks-test-session.md)

[13 张工单](../.scratch/windows-remote/issues/) · [媒体测试参数](../crates/media/README.md) · [安装载荷校验](../packaging/README.md) · [服务端部署和备份](../deploy/README.md)

原始数据见 [Release 4K 长测](results/4k-release.json)、[Release 直连](results/session-release.json)、[限额 TURN](results/session-relay-release.json)和[安装载荷联调](results/package-session.json)。
