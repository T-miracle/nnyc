# Windows 合成画面延迟基准

此目录用于复现 0.1.9 及以前版本的 GStreamer 测量。0.1.10 起的桌面端使用原生媒体管线，当前版本的编号帧验证见 [媒体测试](../../../crates/media/README.md)。


`session_latency.py` 使用两个独立的 `--lab` 身份、本地临时信令库、合成视频和音频。输入仅到达隔离的主机处理器。对比两版时保持 GStreamer 运行时、信令程序、测量插件、GPU、采样数及预热间隔一致，报告记录可执行文件和插件的 SHA-256。

## 无网络自测

在仓库根目录执行，需 Windows、MSVC x64 和本项目的 GStreamer SDK。自测分别用 NVIDIA 硬件及软件 H.264 管道验证四个不同图案编号，接收端为内存 sink。

```powershell
./scripts/lab/video-marker/Build-Marker.ps1
. ./crates/media/env.ps1
python scripts/lab/video-marker/test_marker.py --sdk "$sdkRoot" --marker .local/latency-marker
```

比较接收缓冲时，下面的命令在单个进程中通过内存传递 H.264 RTP 包。默认以交错顺序运行四对 40 ms 和 12 ms 缓冲的硬件管线，每条管线在 60 Hz 帧周期的不同相位发出 37 个标记。报告保留每次发出的编号、匹配时间或缺失记录，从写入共享内存请求计时到对应像素进入解码 sink。运行期间使用 GPU，不打开窗口或网络端口。

```powershell
python scripts/lab/video-marker/test_marker.py --sdk "$sdkRoot" --marker .local/latency-marker --compare-buffers .local/offline-rtp-jitter.json
```

## 双端实测

先运行 `python scripts/lab/session_latency.py --preflight-only --bin-dir <待测包目录> --firewall-checker <新版desk-media.exe路径>`。它让新版检查器只读查询待测媒体程序**实际路径**的有效防火墙策略。旧包只作为查询参数。信令仅在 `127.0.0.1` 监听，客户端向其发起出站连接。媒体程序的 ICE 会监听局域网接口，因此需要判断该程序能否静默运行。有效的应用规则可使开启监听通知的网络通过检查。检查器拒绝或无法给出结论时，驱动在建立会话之前退出。

```powershell
python scripts/lab/session_latency.py --bin-dir <客户端和媒体程序目录> --firewall-checker <新版desk-media.exe路径> --signal <desk-signal.exe路径> --marker .local/latency-marker --report .local/latency-before.json
```

旧版和候选版使用各自原始分发路径。将同一命令的目录及报告名替换成候选版后可重复测量。默认运行三个独立组，各组首次连接使用新进程、独立身份和空的 GStreamer 插件缓存，后两次连接复用这些进程和缓存。Windows 文件缓存与 GPU 驱动缓存由系统管理。控制通道可用后再预热至少四秒；逐会话记录实际帧率、RTT、抖动、收包和丢包数及可用的播放缓冲数据。

| 指标 | 起点 | 终点 |
| --- | --- | --- |
| `connect_ms.decoded_sink` | 写入连接命令前 | 第一个 H.264 解码帧进入主控画面 sink |
| `connect_ms.control_ready` | 同上 | 主控公开状态确认允许操控，约 10 ms 轮询 |
| `input[].ms` | 写入合成输入命令前 | 被控端已处理该事件，约 1 ms 轮询 |
| `input[].decoded_marker_ms` | 同一次输入命令写入前 | 接收端解码 sink 收到携带对应事件编号的帧 |

输入交替使用移动和滚轮，主机观察到每个新事件后，插件在合成图案进入编码器前写入编号。接收端校验前缀、8 位编号和第二行的逐位反色。计时使用同一 Windows QPC 时钟，含夹具响应、GPU 映射及编解码，截止到解码 sink。物理输入设备、显示器扫描输出和跨机器公网条件需另测。省略 `--marker` 时保留定期发布的 `decoded_frame_report`，该指标精度受客户端统计周期影响。
