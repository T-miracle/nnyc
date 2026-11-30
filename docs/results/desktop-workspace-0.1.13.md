# DeskStream 0.1.13 桌面窗口验收

2026-11-28，在 Windows 上启动两个独立设备配置，经回环信令和 WebRTC 建立会话。被控端提供动态图案和两个测试显示器。使用 Windows UI Automation 操作正式界面，使用 Windows Graphics Capture 读取目标窗口的合成画面。

| 场景 | 验证方法 |
| --- | --- |
| 设备主页 | 从「全部设备」筛选在线设备、查看详情，打开设备封面。在 150% DPI 下缩到 640 × 420 逻辑像素，检查连接、传文件、设备列表和设置四个入口的可点击范围。 |
| 独立远程窗口 | 启动会话，检查同一主控进程的两个不同顶层窗口。连续读取远程窗口的视频区域，比较其中的动态图案。 |
| 多屏切换 | 点击「显示屏 2」，核对被控端回报的帧率上限从 120 Hz 变为 60 Hz。通过「切换下一个屏幕」回到第一屏，重新确认 120 Hz 上限可选。 |
| 控制中心 | 在画质菜单选择画质、帧率和码率。按物理屏幕坐标查询 Windows 实际命中的窗口，检查视频层与子菜单的叠放。关闭菜单后检查键盘焦点已回到视频窗口。 |
| 会话工具 | 从菜单打开虚拟键盘、连接详情，从主页文件入口打开会话并等到「发送文件」可用。本次测试覆盖文件入口及就绪状态。 |
| 退出与重连 | 分别在控制中心退出、用窗口系统关闭命令结束，检查原主页的窗口句柄，随后从原主页重新连接。 |

实测截图和逐项结果保存在 [预览及回执](../../dist/desktop-workspace/preview/) 中，回执记录参与测试的客户端 SHA-256。安装包经独立解包，与发布输入逐项核对客户端、媒体程序、服务程序和许可文件，并运行离线 H.264 硬件解码检查。工作区 Release 测试通过 87 项，10 项标记为忽略。随后使用真实笔记本 TMIRACLE 验证了独立窗口、两块显示器的往返切换和菜单码率回传，详见[笔记本双屏实测](desktop-workspace-0.1.13-physical.md)。

[Windows x64 安装包](../../dist/desktop-workspace/DeskStream-0.1.13-windows-x64.exe) 的 SHA-256 为 `1618b470bf74fb21370a2c030eb00184e315743f775a5c76dff0eacc76755436`。

## 主页封面

设备封面随应用本地加载。使用内置 ImageGen 生成原创风景图，转换为 [device-cover.jpg](../../crates/client/assets/device-cover.jpg) 并嵌入客户端。实际生成提示如下。

> A panoramic photographic wallpaper for the device cover in a polished Windows remote desktop application. Create an original photographic mountain valley, muted midnight blue granite cliffs on the sides, lush deep green fir trees, a delicate waterfall center-right in gentle sunlight and subtle mist, tranquil stream in the lower foreground. Wide cinematic landscape composition suitable for 2.5:1 crop. Keep the middle and bottom a little darker so white UI text added by the app will stay readable. High quality professional nature photograph. No lettering, UI, imprinted graphics, logos, devices, people or frames.
