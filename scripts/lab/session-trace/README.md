# Windows 双端会话诊断

两台电脑分别安装 DeskStream 0.1.10，并将与该版本匹配的诊断压缩包完整解压。使用原 Windows 登录用户运行。诊断程序从解压目录或 DeskStream 安装目录加载同版本的原生编解码 DLL。

1. 准备切换客户端前，请先确认没有活动会话。正常结束活动会话会按产品设计锁定被控机，需要在现场解锁。
2. 在被控机双击 `Host-Trace.cmd`，在主控机双击 `Viewer-Trace.cmd`。如果出现 `PROFILE_BUSY`，用右上角 × 关闭占用该配置的旧 DeskStream 窗口，保留登录状态。启动器会自动等候 90 秒。仍提示占用时，保留原服务状态并回传这一提示。
3. 被控机使用原桌面客户端的默认配置。主控机沿用 `%LOCALAPPDATA%\DeskStream-Cloud\link.namichong.com\viewer`，只允许发起连接。如果诊断窗口提示登录，请本人登录原账号。在被控机保持普通桌面已解锁，并确认界面上的按钮显示「关闭被控」。
4. 主控机点「连接 TMIRACLE」，等待首帧或应用报告超时。两端都保持窗口打开。客户端从本次协商开始分别记录一份 JSONL，连接开始前文件为空属于正常情况。
5. 将两台电脑在 `%LOCALAPPDATA%\DeskStream-Diagnostics` 下本轮新生成的 `Host-*.jsonl` 和 `Viewer-*.jsonl` 配对分析。这些文件含时间戳、同一会话标识、协商阶段、媒体计数以及客户端可用的采集和解码信息。原始视频、密码及 SDP 内容均不写入报告。

包中的 `desk-service.exe` 用于普通会话的显示状态看护，入口保持系统中原有 Windows 服务的配置。诊断结束，正常关闭诊断窗口后可如常打开已安装的 DeskStream。
