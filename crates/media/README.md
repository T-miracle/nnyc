# Windows 媒体进程

`desk-media host` 和 `desk-media viewer` 各自负责一个会话。应用通过标准输入输出传递逐行 JSON。首条命令必须是 `init`。进程收到 `close` 或标准输入关闭后释放管线。登录、设备授权、多屏拓扑和文件落盘由上层应用处理。

## 构建与运行

在 Windows x64 上安装 GStreamer MSVC x86_64 开发包，选择含 Development headers 的安装类型。本项目在 GStreamer 1.28.9 上验证。开发终端执行以下命令。非默认 SDK 路径可传给 `env.ps1 -Sdk`。[GStreamer 官方下载](https://gstreamer.freedesktop.org/download/)

```powershell
. ./crates/media/env.ps1
cargo build -p desk-media
python crates/media/tests/loopback.py target/debug/desk-media.exe
```

部署时，将与构建时匹配的 GStreamer 运行时 `bin` 放入子进程的 PATH，并保留相邻的 `lib/gstreamer-1.0` 和 `libexec`。运行时需要 webrtc、nice、dtls、sctp、RTP、D3D11、WASAPI2、H.264 及 Opus 插件。NVENC、Intel QSV、AMD AMF 和 Media Foundation 按可用工厂选择。真实抓屏要求硬件编码器，开发测试还支持软件测试源。

## 运行协议

| 类型 | 方向 | 字段与行为 |
| --- | --- | --- |
| `init` | 输入 | `profile` 取 `low/balanced/high`。主机可传 GDI `device` 或 `monitor` 下标，默认主屏。控制端可传父窗口 `hwnd` 和 `muted`。两端均可传 `ice_servers` 数组和 `relay_only`。 |
| `ready` | 输出 | 媒体图已启动，主机返回 `encoder` 工厂名。 |
| `sdp` | 双向 | `kind` 和 `sdp`。主机发 offer，控制端回 answer。 |
| `ice` | 双向 | `mline`、`candidate`。进程在远端 SDP 生效后应用暂存候选。 |
| `state`、`channel` | 输出 | 分别报告 RTC 连接状态和有序可靠数据通道的 `open` 布尔值。 |
| `data` | 双向 | `payload` 为应用 JSON。文件采用接收端确认的分块发送。长文本经过 JSON 转义后超过 48 KiB 时，媒体进程以 24 KiB 为单位分片并在对端重组，单条上限 1 MiB。 |
| `monitor` | 主机输入 | `device` 优先于 `index`。重启指定抓屏源，保留 RTC 会话。需要确认来源切换时附加 `epoch`，为无符号 64 位整数。 |
| `monitor_ready` | 主机输出 | 旧采集任务停止，新采集源送出首个缓冲区后，返回请求的 `epoch`。上层此时可以向控制端发送新画面确认请求。 |
| `geometry` | 主机输出 | `source_width/source_height` 为源物理像素，`width/height` 为编码尺寸。 |
| `quality` | 主机输入/输出 | 改变采集帧率、缩放和编码码率。中继采用 720p30、2.5 Mbps 视频档位。 |
| `mute` | 控制端输入/输出 | `muted` 只改变本机播放音量。 |
| `audio_state` | 输出 | WASAPI 设备进入 `playing` 或 `reconnecting`。采集端和播放端的系统音频设备都与 RTC 使用独立的 GStreamer 管线，临时不可用时每两秒重试。 |
| `stats` | 输出 | 每秒返回选中 ICE 候选对路径、实测 `rtt_ms`、RTP `kbps`、收包/丢包、视频尺寸；控制端同时给出 `frames`、`fps`、`decoded_frames`、`audio_buffers`。 |
| `error` | 输出 | `message` 为错误。致命媒体错误导致进程以非零状态退出。 |

每个 ICE 配置的 `urls` 为字符串数组，TURN 另带 `username` 和 `credential`。控制端视频区域使用 HWND 时，媒体进程会在其下创建能由 GStreamer 子类化的同进程窗口，按父窗口客户区尺寸缩放并保留宽高比。视频窗口禁用输入，键鼠继续由应用处理。

## 双进程验证

以下命令使用真实桌面和 WASAPI loopback，控制端渲染到隐藏测试窗口并静音。可传 `--device`、`--switch-device`、`--switch-profile` 验证运行中切换。向独立虚拟播放设备送入已知音频时，使用 `--capture --loopback-device <设备 ID>` 可验证真实系统回录、解码 PCM 以及静音和恢复，同时保留系统默认音频设备。默认测试采用动态视频和合成音频，测试脚本同时确认两个方向的 Unicode 应用数据、渲染帧计数、解码音频和实际路由。

```powershell
python crates/media/tests/loopback.py target/debug/desk-media.exe --capture --preview --profile high
python crates/media/tests/loopback.py target/debug/desk-media.exe --large-text
python crates/media/tests/loopback.py target/debug/desk-media.exe --preview --profile high --seconds 600
```

测试 TURN 时给进程设置 `DESK_TEST_TURN_URL`、`DESK_TEST_TURN_USER`、`DESK_TEST_TURN_PASSWORD` 并传 `--turn --profile high`。`--fallback-turn` 保留普通 ICE 策略，并在信令中仅转发中继候选。脚本要求两端选择中继，主机以低档启动、控制端收到对应尺寸；普通策略测得直连后会恢复所选画质。合成源的无窗口测试还会检验解码 PCM 的非静音、静音及恢复三种状态。平均帧率取两次渲染计数差除以实测时长，RTT 取 RTCP 或数据通道 ping 往返时间。跨 NAT 画面表现、真实屏幕可见性及输入到呈现的延迟需要用相应设备单独测量。

## 解码像素中的窗口编号

在已解锁的专用测试桌面上，用两个终端分别运行窗口夹具和光学验证器。保持夹具两行黑白方格完整可见，采样期间保持窗口位置及屏幕模式稳定。下例假定在仓库根目录执行，日志文件名应为未使用过的路径。

```powershell
# 终端 A
./scripts/desktop-probe.ps1 -Seconds 180 -Log "$PWD/target/probe-run.jsonl"
```

```powershell
# 终端 B
. ./crates/media/env.ps1
cargo build -p desk-media --features optical-check --target-dir target/optical-check
python crates/media/tests/loopback.py target/optical-check/debug/desk-media.exe --capture --profile high --fixture-log target/probe-run.jsonl --optical-log target/decoded-run.jsonl --seconds 5
```

验证构建按夹具日志中的源屏位置读取接收端解码像素。每帧采样 48 个单元中心，以 `0xCB` 前缀和第二行逐位反码校验 16 位窗口编号。通过要求至少三个不同编号，且每个都出现在夹具绘制日志中。接收日志只含编号、时间与尺寸。此方法定位到解码阶段，另行测试实际屏幕呈现和输入事件。运行 `cargo test -p desk-media --features optical-check` 可以单独验证已知编号经过 H.264 编码、RTP 打包解包、硬件解码及像素读取的结果。
