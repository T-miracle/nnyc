# Windows 媒体进程

`desk-media host` 和 `desk-media viewer` 各自负责一个会话。应用通过标准输入输出传递逐行 JSON。首条命令必须是 `init`。进程收到 `close` 或标准输入关闭后释放管线。登录、设备授权、多屏拓扑和文件落盘由上层应用处理。

## 构建与运行

Windows x64 构建使用 MSVC 和 Windows SDK。首次准备精简的 H.264 SDK 时，从仓库根目录运行以下命令。构建脚本使用 WSL Ubuntu x64 的 bash、make、tar、dpkg-deb、pkg-config 和宿主 C++ 编译器，工具链和库版本由下载清单固定。

~~~powershell
python packaging/codecs/fetch.py .tools/native-codecs
wsl -e bash packaging/codecs/build.sh .tools/native-codecs .tools/native-codecs/sdk
~~~

```powershell
. ./crates/media/env.ps1
cargo build -p desk-media
python crates/media/tests/loopback.py target/debug/desk-media.exe
```

Windows 客户端从 0.1.8 开始统一使用原生 Google libwebrtc。Rust 通过 reactor-webrtc 0.32.0 调用 PeerConnection，处理 ICE、DTLS、音视频 RTP/RTCP、拥塞控制和数据通道。[reactor-webrtc 源码](https://github.com/reactor-team/reactor-webrtc/tree/v0.32.0)

两个 0.1.8 端点会在 SDP 中协商版本化的桌面控制通道。底层 SCTP DataChannel 关闭排序和重传，上层 KCP 保证消息按序到达，Reed–Solomon 校验分片可提前恢复部分丢包。键鼠、剪贴板、文件块和控制消息共用该通道。单次发送最多 4 个数据分片，附 1 或 2 个校验分片。遇到旧对端时使用同一个 PeerConnection 的标准可靠数据通道。音视频分别使用 H.264 和 Opus。

首次构建会下载固定版本的 libwebrtc 预编译库。Windows x64 需要 Git for Windows 提供的 sha256sum 和兼容的 MSVC C++ 标准库。本机使用 MSVC 14.52 x64 的 libcpmt.lib，可通过 DESKSTREAM_NATIVE_STL_DIR 指定其目录。

被控端按 HMONITOR 获取 DXGI 桌面，静止时复用上一帧。某些显示器在首张桌面画面之前会提供不同格式的鼠标更新。此时用 GDI 补齐画面和指针并保留 DXGI，下一张兼容的桌面画面可立即使用。实际桌面画面格式不兼容时，整帧使用 GDI，编码器直接读取可复用的位图。

DXGI 暂时失效时，同一显示器的 GDI 会持续抓屏。首次重试间隔为 1 秒，连续失败后最多延长至 30 秒，拿到新的 DXGI 帧后恢复。

旋转屏读回时校正方向。同卡 NVENC 或 AMF 可使用 D3D11 视频处理器直接把未旋转的桌面纹理缩放成 NV12。每个编码候选都用实际输入验证首个 IDR。软件兼容模式使用 GDI、OpenH264 和 FFmpeg 软件解码。

接收端优先使用 FFmpeg D3D11VA 硬解。D3D11 视频处理器将解码纹理直接绘制到控制端交换链，并保持长宽比。软件解码画面经 libswscale 转换后上传到同一窗口。系统声音由 WASAPI 以共享模式回录，WebRTC 负责 Opus，控制端通过 WASAPI 渲染到播放设备。安装包携带可独立替换的编解码 DLL，开发运行时也可以通过 env.ps1 选择 SDK。

## 运行协议

| 类型 | 方向 | 字段与行为 |
| --- | --- | --- |
| `init` | 输入 | `profile` 取 `low/balanced/high`。主机可传 GDI `device` 或 `monitor` 下标，默认主屏。控制端可传父窗口 `hwnd` 和 `muted`。两端均可传 `force_software`、`ice_servers` 数组和 `relay_only`。 |
| `ready` | 输出 | 媒体图已启动。主机返回实际的 `capture_source`、`encoder` 和生效的 `profile`，控制端返回 `decoder`。 |
| `sdp` | 双向 | `kind` 和 `sdp`。主机发 offer，控制端回 answer。 |
| `ice` | 双向 | `mline`、`candidate`。进程在远端 SDP 生效后应用暂存候选。 |
| `state`、`channel` | 输出 | 分别报告 RTC 连接状态和有序可靠数据通道的 `open` 布尔值。 |
| `data` | 双向 | `payload` 为应用 JSON。文件采用接收端确认的分块发送。长文本经过 JSON 转义后超过 48 KiB 时，媒体进程以 24 KiB 为单位分片并在对端重组，单条上限 1 MiB。 |
| `monitor` | 主机输入 | `device` 优先于 `index`。重启指定抓屏源，保留 RTC 会话。需要确认来源切换时附加 `epoch`，为无符号 64 位整数。 |
| `monitor_ready` | 主机输出 | 新采集源送出首个带有该 `epoch` 的 H.264 视频帧时返回。主控通过 `watch_frame` 等待目标画面的实际呈现。 |
| `geometry` | 主机输出 | `source_width/source_height` 为源物理像素，`width/height` 为编码尺寸。 |
| `quality` | 主机输入/输出 | 改变串流分辨率。直连硬编默认 60 fps，独立帧率上限支持 30、60、90、120 fps，受被控显示器当前分辨率的最高刷新率限制。中继从 720p30、2.5 Mbps 起步。 |
| `video_limits` | 主机输入 | `limits.max_kbps` 是视频码率上限，缺省或旧版 null 使用 30000；新版主控可设 1000–500000 kbps。状态中的 `video_limits.kbps` 是确认的上限，`encoder_kbps` 是当前编码器配置值。 |
| `mute` | 控制端输入/输出 | `muted` 只改变本机播放音量。 |
| `audio_state` | 输出 | WASAPI 设备进入 `playing` 或 `reconnecting`。采集和播放各自在独立线程上访问设备，设备临时不可用时每两秒重试。 |
| `stats` | 输出 | 每秒返回后端、控制通道协议 `control_transport`、校验恢复的数据分片计数 `control_fec_recovered`、选中的 ICE 路径、`rtt_ms`、`kbps`、包计数和视频尺寸。主机提供 `capture_source`、`encoder`、协商的 `capture_fps`、`capture_caps`、`encoder_caps`。控制端提供 `decoder`、`decoder_caps`、实际 `frames`、`fps`、`decoded_frames` 和 `audio_buffers`。两端的 `compatibility` 分别表示本端使用软件编码档或软件解码。 |
| `error` | 输出 | `message` 为错误。致命媒体错误导致进程以非零状态退出。 |

每个 ICE 配置的 `urls` 为字符串数组，TURN 另带 `username` 和 `credential`。控制端传入 HWND 时，媒体进程在其下创建子窗口，通过 D3D11 交换链按父窗口客户区尺寸呈现画面，并保留宽高比。视频窗口禁用输入，键鼠继续由应用处理。

## 双进程验证

以下命令使用真实桌面和 WASAPI loopback，控制端渲染到隐藏测试窗口并静音。可传 `--device`、`--switch-device`、`--switch-profile` 验证运行中切换。向独立虚拟播放设备送入已知音频时，使用 `--capture --loopback-device <设备 ID>` 可验证真实系统回录、解码 PCM 以及静音和恢复，同时保留系统默认音频设备。默认测试采用动态视频和合成音频，测试脚本同时确认两个方向的 Unicode 应用数据、渲染帧计数、解码音频和实际路由。

```powershell
python crates/media/tests/loopback.py target/debug/desk-media.exe --capture --preview --profile high
python crates/media/tests/loopback.py target/debug/desk-media.exe --capture --preview --software --profile balanced --switch-profile high --reselect-monitor
python crates/media/tests/loopback.py target/debug/desk-media.exe --large-text
python crates/media/tests/loopback.py target/debug/desk-media.exe --preview --profile high --seconds 600
```

在两端均无硬件编解码器的环境下，传入 `--capture --expect-auto-software` 可验证自动回退，脚本按普通模式启动进程并核对双方工厂名、协商参数和接收端的实际帧数。宿主软件兼容档、硬编回归和光学窗口编号的实测记录见 [Windows 媒体测试结果](../../docs/results/compatibility-windows.json)。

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
