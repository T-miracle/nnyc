# DeskStream 0.1.37：Intel GPU 输入兼容与双机诊断

0.1.36 实体 TMIRACLE 在 1080p / 30 Mbps 下约 56.78–58.15 fps，QSV 仍使用 CPU 像素回退。动态段平均编码 14.86 ms、解码 0.20 ms；此前的无丢包区间还发生过 37 次参考链拒绝。结果与限制见 [0.1.36 实体记录](clear-60fps-0.1.36.md)。

此次保持默认 30 Mbps、自定义码率和 60 fps 设置不变。QSV 显存帧池改为固定 16 个表面，兼容旧 Intel Media SDK 运行库；不增加编码器 async_depth 或播放队列。FFmpeg 明确指出动态池需要 oneVPL GPU runtime 2.9+，见 [AVQSVFramesContext](https://ffmpeg.org/doxygen/trunk/structAVQSVFramesContext.html)。这证明旧实现存在兼容限制，尚不能仅凭接口文档认定是 TMIRACLE 的具体失败原因。

新增 metadata-only 诊断 `gpu_fallback: [stage, code]`：1 分配/未找到编码器，2 D3D 设备初始化，3 QSV 导入，4 帧池分配，5 帧池初始化，6 编码器打开，7 首帧编码，8 未获得 IDR。错误码为对应 API 数值；第 8 阶段码为 0。保留已选编码器的回退原因，不会因为成功打开 CPU 版本而覆盖。码率替换继续携带原来的回退原因。

主控 GUI 报告增加实际 `present_gap_p95_ms` / `present_gap_max_ms`，并把损坏原因区分为序号缺口、slice CRC、缺失/损坏标记、等待关键帧、解码器报告损坏。所有原有丢弃损坏帧和请求关键帧规则保持不变。计数来自真正 Present；不记录屏幕像素、键盘文本或认证信息。

## 已运行的本机验证

- 编解码/连续性回归：9 通过，6 忽略；GUI 报告字段回归通过；显式运行的 GPU 纹理编码回归通过（本机 NVENC/AMF，无 Intel 设备）。
- 三个 Windows release 入口构建成功；安装包 SHA-256、内置文件、许可说明、离线 H.264 硬解和 ICE 前网络策略检查全部通过。
- 25 秒真实抓屏回环，1080p60，持续缩放预览窗口 432 次，并切换 18 / 8 / 30 Mbps：实际呈现平均 58.23 fps，损坏帧 0，丢包 0，编码器重启 0。控制通道 250 次探测，往返 P95 为 47 ms；这不等于物理按键到画面的延迟。
- 回环记录的最大呈现间隔为 114.36 ms，因此不能把平均帧率通过解释成每帧均稳定在 16.7 ms 内。完整输出在 `.local/fps037-loopback.log`。

## 安装包

`dist/clear-60fps/DeskStream-0.1.37-windows-x64.exe`，43,258,562 字节。

SHA-256：`27c11cdd237f562eff33ac1ef9c7a53cb585ca7a3de2fdae982e97b994f1b0f1`。

必须由笔记本升级后的 `encoder_gpu_input`、`gpu_fallback` 和持续动态双机测量确认效果；本机无 Intel 显卡，不能将 NVENC/AMF 回归当作 QSV 实机通过。实际双机结果见下节。

## 实体 TMIRACLE 复测：未通过帧率目标

两端已安装 0.1.37，本机安装的三个二进制与发布构建 SHA-256 一致；LocalSend 显示笔记本安装包接收完成，用户确认完整安装并允许被控。

实测同一台 TMIRACLE，1080p / 60 fps / 30 Mbps，UDP 直连。178.229 秒区间平均实际呈现 **54.41 fps**，平均编码 **17.12 ms**，平均解码 **0.24 ms**，最大呈现间隔 **89.44 ms**。参考链拒绝 0、编码器重启 0；RTP 累计丢包增加 511，不能声称网络无丢包。区间包含 TestUFO 动画、LocalSend 部分遮挡和用户窗口操作，不是统一场景的性能 A/B 比较，也没有测出物理按键到画面的 P95。

`gpu_fallback=[3,-1313558101]`：失败发生在 QSV 设备派生，帧池初始化尚未执行。固定池兼容修改没有解决这台机器的问题，不能写成 QSV 显存输入已修复。实际仍为 WGC + QSV CPU 输入。用户提供硬件为 Intel Iris Xe 与 NVIDIA GeForce MX450。后续改进转向已确认的 BGRA 回读/CPU 转换开销，并保留实际采集适配器和回读量诊断。

完整脱敏结果：[clear-60fps-0.1.37-physical.json](clear-60fps-0.1.37-physical.json)。
