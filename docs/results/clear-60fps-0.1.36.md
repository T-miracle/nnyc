# DeskStream 0.1.36：清晰度、连续出帧和响应

日期：2026-11-29。目标是 TMIRACLE 在默认 30 Mbps、自定义码率继续可用的前提下，普通桌面动态画面稳定接近 60 fps；保留损坏图片拒绝机制，不能通过显示花屏或积压操作换取帧数。本文区分本机回环与笔记本实际验收。

## 已定位的问题

0.1.35 双机记录的稳定区间（`viewer-resize035-20261129-211233.jsonl`，1795958189000–1795958424362）实际显示 27.62 fps。被控端 GDI 抓屏、QSV 编码，目标设置 60 fps/30 Mbps。新增 `--min-fps 58` 后，连续性检查明确失败；设置值不能作为已达到的帧率。

本机真实抓屏/编码预算测试：GDI 抓屏平均 27.36 ms，加上 NVENC 编码 6.02 ms，吞吐约 29.95 fps；DXGI 采集 5.59 ms、编码 1.45 ms，吞吐约 142.06 fps。这只证明本机的 CPU 抓屏路径足以成为瓶颈，不能直接替代 TMIRACLE 的 Intel 性能测量。

另在无丢包的真实 WebRTC 回环中，逐帧编号确认发送端连续、接收端周期性缺失图片。旧的接收 transform 返回 Drop，自研解码虽然完成，WebRTC 没有进入 FrameDecoded，RTP 历史无法正常释放。序列回绕会清空接收记录，导致参考帧缺失和额外关键帧恢复。15 秒回归得到 16 次损坏预测链，形成可重复的失败检查。

## 实现

- Windows Graphics Capture 作为 DXGI 不可用时的 GPU 回退，初始化在后台进行，保留 GDI 兜底。回归注入 DXGI 不支持错误，旧实现三秒内停留在 GDI，新实现取得 GPU 纹理。没有增加采集选择器或用户手动确认窗口。
- QSV 可直接接收同一显卡上的 NV12 视频内存帧，避免抓屏纹理回读 CPU 再上传。对齐后的表面按实际编码宽高写入，保持 1080p 内容比例。GPU 初始化期间暂缓开启临时 GDI 编码器，等待上限 250 ms，已有预览继续显示。
- QSV 码率变更在后台初始化替代编码器；旧编码器继续输出，替代编码器产生独立关键帧后才切换，避免直接重置活动参考链。
- 本地 libwebrtc 绑定增加显式 `external-h264` 编译选项。接收 transform 将数据交给现有 FFmpeg/D3D11 工作线程，再 Forward 给无二次解码的消费端，以推进 RTP 历史清理。显示帧数仍来自真实 D3D11 Present，完整性检查、丢包后的关键帧恢复保持启用。
- 回传采集、编码、提交耗时，GPU 输入状态、采集错误码、背压计数，以及实际呈现帧间隔。临时逐帧调试输出已移除，不记录键盘内容或认证信息。
- 默认 30000 kbps、自定义 1–500 Mbps 和原有设备偏好保持不变。

相关接口依据：[WebRTC 接收历史清理](https://webrtc.googlesource.com/src/+/a5ddff6086d96fd2356ad6c521525ea2803f7988/video/rtp_video_stream_receiver2.cc)、[WebRTC 解码返回与 FrameDecoded](https://webrtc.googlesource.com/src/+/a5ddff6086d96fd2356ad6c521525ea2803f7988/video/video_receive_stream2.cc)、[Windows CreateForMonitor](https://learn.microsoft.com/windows/win32/api/windows.graphics.capture.interop/nf-windows-graphics-capture-interop-igraphicscaptureiteminterop-createformonitor)、[Intel 编码重置契约](https://intel.github.io/libvpl/latest/API_ref/VPL_func_vid_encode.html)。QSV 旧版 -22 的具体驱动触发条件仍不能仅凭该契约认定。

## 本机已运行的验证

环境：本机 Windows、真实 4K 桌面采集缩放到 1920×1080、NVENC、WebRTC UDP 回环、D3D11VA 硬解和隐藏测试 HWND。测试窗口只操作自己创建的句柄。结果不等同于异机动态内容、实体屏观感或按键到画面验收。

| 检查 | 结果 |
| --- | --- |
| 两分钟 30 Mbps 连续回环 | 实际平均 59.44 fps；零损坏预测链；零编码器重启；最大呈现间隔 60.25 ms |
| 同时发送控制消息 | 1,210 次往返；P95 47 ms，包含 IPC 和脚本调度；旧版同条件短测 P95 同为 47 ms |
| 30 → 18 → 8 → 30 Mbps，437 次移动/缩放 | 25 秒平均 59.99 fps；零损坏预测链、零编码器重启；控制往返 P95 47 ms；最大呈现间隔 96.09 ms |
| NVENC/AMF GPU 色条硬编硬解 | 最大读回色差 1/255；没有降低清晰度断言 |
| DXGI 不可用后的 WGC 回退 | 真实显示器测试通过，返回 GPU 纹理 |

对应记录：`.local/fps036-budget-before.log`、`fps036-reference-red.log`、`fps036-reference-green.log`、`fps036-soak.log`、`fps036-control-baseline.log`、`fps036-rate-resize.log`、`fps036-gpu.log`、`fps036-wgc-green.log`。回环新增 `--min-fps`、`--max-damaged`、`--control-probes` 和 `--cycle-bitrate` 验收参数。

## 双机测试前的验收要求

TMIRACLE 的 Intel QSV GPU 路径和回退原因须在安装新版后由实际 telemetry 确认。本机没有 Intel 显卡，不能把 NVENC/AMF 测试标为 QSV 已验证。需要在普通桌面动态内容下记录至少 60 秒实际呈现帧率，观察文字、窗口拖动、滚动、色块恢复，以及主控移动/缩放后连续显示；随后通过实际键盘/鼠标操作确认响应。控制通道往返耗时不等同于按键到可见画面的延迟。

安装、包校验和双机记录将在执行后补入本页。工单 07 等既有待验收项不因这次视频优化自动完成。

## 完整回归补充

Release workspace 测试为 131 通过、2 失败、26 默认忽略。两项失败与 0.1.35 相同，均是本机系统箭头指针像素测试（`negotiated_standard_cursor_leaves_its_pixels_clean`、`pointer_repaint_reuses_gpu_texture_and_erases_previous_cursor`）；没有修改相关断言，不能称全项目测试全绿。

随后显式运行并通过 GPU 色条、硬解丢参考帧后恢复、宽高比例、没有新视频帧时调整窗口、DXGI 访问丢失恢复的硬件测试。WGC 新增关闭回归曾复现 0xc0000005：短期会话释放 MTA 后，仍有纹理/WinRT 缓存和异步关闭资源存活。改为整个媒体工作进程只保留一次 MTA 生命周期，捕获会话仍正常 Close；连续两次独立进程、每次四轮打开/关闭验证通过，见 `fps036-wgc-lifetime.log` 和 `fps036-unsupported_duplication_recovers_gpu_capture.log`。

0.1.35 被控进程与新版主控回环也通过：12 秒实际 59.05 fps，零损坏预测链，最大间隔 52.20 ms。全软件回环、音频播放/静音恢复通过（720p30，符合原有软件回退限制）。软件回退测试不计入 60 fps 硬件目标。

本机回环原始结果摘要保存在 [clear-60fps-0.1.36-local.json](clear-60fps-0.1.36-local.json)。

## 安装包

`dist/clear-60fps/DeskStream-0.1.36-windows-x64.exe`，43,259,434 字节。

SHA-256：`21c5fddc8647e311c3bc9ed74cf5683afd1fe4e171665983b2a974bfad2de660`。

Release 主控、媒体、服务构建成功；安装包解包逐项核对三份程序和许可、Windows 会话通知、隔离运行库、D3D11 H.264 解码，以及网络策略检查入口均通过。没有 TightVNC。记录为 `.local/fps036-release.log`、`fps036-package.log`、`fps036-verify.log`；依赖许可已按当前 Cargo.lock 更新。

本机仅主控安装于 22:38 完成，安装日志 `.local/fps036-install.log` 显示成功且无需重启；三份已安装 EXE 的 SHA-256 均与此次构建一致。新主控 PID 15652，诊断记录 `viewer-clear036-20261129.jsonl`。

LocalSend 中已观察到 `DeskStream-0.1.36-windows-x64.exe` 发送完成（100%）；目标为用户先前确认的笔记本「坚定的土豆」。用户随后确认两端已安装、笔记本解锁并允许被控，开始以下实体测试。

## 0.1.36 实体双机结果：有提升，未完全达到稳定 60 fps

正常安装入口连接同一台 TMIRACLE，1920×1080、30 Mbps、60 fps 上限、UDP 直连。实际路径为 WGC → Intel QSV → D3D11VA。DXGI 返回 `0x887a0004` 后已使用 WGC；QSV 的 GPU 输入未启用，仍回读像素后编码，不能称为 QSV 零拷贝通过。

| 场景 | 实际结果 |
| --- | --- |
| 普通桌面及打开浏览器，198.4 秒 | 56.78 fps；单秒 P5 50.90 fps；37 次参考链拒绝，RTP 统计未丢包。未达到 58 fps 门槛 |
| TestUFO 60 Hz 动画及主控窗口变化，289.0 秒 | 58.15 fps；单秒 P5 54.78 fps，最低 51.51；一次参考链恢复；552 个累计丢包。平均门槛通过，但不能称稳定满 60 |
| 编码和解码 | 动态段平均编码 14.86 ms，解码 0.20 ms；GPU 编码输入为 false；无编码器重启 |
| 窗口与基本输入 | 主控最大化到 2560×1392、还原到 1123×721、移动后缩窄到 943×721，保持比例、没有重新协商，动画持续更新。远端浏览器还原/双击最大化、点击数字框并按 Up 从 3 改为 4均有可见反馈 |

没有观察到持续块状残影；损坏预测链被拒绝不能算零损坏。该 JSONL 为每秒采样，不能据此证明没有亚秒停顿。原生拖动远端浏览器的两次操作未观察到窗口位置/尺寸改变，不能算拖拽通过；也尚未完成异机按键到画面 P95 测量。主控仍保留会话，未锁定、注销笔记本。

可复核摘要：[clear-60fps-0.1.36-physical.json](clear-60fps-0.1.36-physical.json)。用 `scripts/lab/assert-video-continuity.py` 的 `--min-fps 58` 检查普通桌面区间得到 FAIL，动态图区间得到 PASS。下一增量针对 QSV 帧池兼容，并回传 GPU 回退阶段、呈现间隔和预测链拒绝原因；不把本轮结果写成全部验收通过。
