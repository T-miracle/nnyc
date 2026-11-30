# DeskStream 公网部署与 13 项工单验收记录

2026 年 11 月 25 日，`https://link.namichong.com` 上线。云端登录、设备授权、同账号可见、跨账号拒绝、撤销，以及恢复到独立容器后的登录和密码重置均已验证。**两台物理 Windows 电脑的诊断客户端已通过公网中继显示真实桌面，13 项工单仍有待验收功能。** 先前五次主控连接 Win11 客机均未收到首帧，工单 07 的远程首次登录、解锁和 UAC 操作仍缺实现。[公网部署实测](results/cloud-deployment-20261125.json) · [真实双机记录](windows-vm-acceptance.md)

两个 0.1.2 Windows 测试客户端使用不同身份和收件目录，在同一台电脑上生成动态画面和测试音。双向中文剪贴板、两个方向的文件 SHA-256、传输中撤销设备和拒绝重连均通过。两种选路实测如下。[公网会话明细](results/cloud-deployment-20261125.json)

| 公网信令下的选路 | 接收端观测 | 补充验证 |
|---|---|---|
| 强制公网 TURN，两端均选中 `relay`，两个媒体进程均连接云端 3478/TCP | 1280×720，36.047 秒内接收端视频输出增加 806 帧，平均 22.36 fps，非静音音频缓冲增加 3,035 个 | 接收端 RTP 计数增加 12,710 个收到的包和 970 个丢失的包，音视频 RTP 汇总丢包率约 7.09%。随后传文件期间，控制命令到隔离输入处理器 P95 为 26.32 ms |
| 默认 ICE，两端均选中 `lan` | 1920×1080，12.016 秒内接收端视频输出增加 663 帧，平均 55.18 fps | 仅中断测试端的两个 WebSocket 后，6.172 秒建立新会话，视频和非静音音频恢复增长 |

中继帧率采样期间尚未发送测试文件。视频目标为 720p30、2.5 Mbps，Opus 目标为 96 kbps。coturn 对每个分配每方向限 3 Mbps，总容量每方向 6 Mbps。当前计数无法确定 RTP 丢包发生在哪一段。[公网会话明细](results/cloud-deployment-20261125.json)

## 物理双机首帧复测

主控普通窗口连接物理被控机 `TMIRACLE` 后留下了 55 个样本，跨度 54.498 秒，RTP 收包、解码、显示帧均为 0，接收分辨率 0×0，选路一直是 `unknown`。被控机随后在本地以 720p30 测了两次。先运行的 D3D11 抓屏与 Intel QSV 硬编在 21.686 秒就绪、22.277 秒生成提议。随后运行的 GDI 抓屏与 x264 软编在 0.255 秒就绪、1.299 秒生成提议。就绪时间相差 21.431 秒。探针没有远端对等设备，也没有配置 STUN 或 TURN。两次测试同时改变了抓屏方式和编码器，且顺序固定，因此仍需区分采集初始化、编码器探测和首次启动预热的影响。[物理双机实测摘要](results/physical-pair-20261125.json)

16:40 的新会话中，主控从收到服务器会话授权起计时，16.744 秒收到提议，17.091 秒写回应答，19.273 秒打开数据通道，19.730 秒的采样首次记录到画面，20.734 秒的采样首次确认可操作。被控端使用 D3D11 桌面采集和 Intel QSV 硬编，主控使用 D3D11 硬解。首个有画面的样本之后，60.333 秒内增加 1,130 个显示帧，平均 18.73 fps，分辨率 1280×720。61 个样本均记录为公网中继，接收端 RTT 中位数 34.10 ms。该轮未发送键鼠操作。先前会话缺少对应的协商事件，尚无法判断两次表现差异的具体原因。[真实会话时间线和计数](results/physical-pair-20261125.json)

被控机和主控机的日志已按会话编号和互相对应的设备标识配对。被控端在授权后 0.169 秒启动媒体进程，16.083 秒收到就绪事件，两者相隔 **15.914 秒**。从就绪到写出提议耗时 0.643 秒，从写出提议到收到应答耗时 0.381 秒，均由被控机自身时钟计量。两端均记录到中继路径。媒体就绪之前缺少内部阶段计时，现有数据尚不能把这段等待归到某个插件、编码器或采集设备。[双端配对计时](results/physical-pair-20261125.json)

物理机复测可用双端 GUI 诊断包。被控端使用 `Host-Trace.cmd`，主控端使用 `Viewer-Trace.cmd`。拿到同次连接的两份 JSONL 后，在仓库根目录运行 `python scripts/lab/session-trace/compare_reports.py <Host报告路径> <Viewer报告路径>`，按会话编号核对本机看护就绪、启动媒体进程、收发提议和应答，再核对实际路径、解码帧和显示帧。[诊断包运行说明](../scripts/lab/session-trace/README.md)

## 11 月 27 日笔记本局域网直连

新版主控连接 `TMIRACLE`，17.595 秒收到提议，19.033 秒的样本首次显示 9 帧，分辨率为 1280×720。20.039 秒的样本已切为 1920×1080，控制通道就绪。在此后连续 60.292 秒内，61 个样本均选中 LAN，显示计数增加 1,596 帧，平均 26.47 fps，接收端记录 13,535 个 RTP 包、0 个丢包，RTT 中位数 1.91 ms。桌面动态内容未标准化，硬件路径仍为 D3D11 抓屏、Intel QSV 编码和 D3D11 解码。[新版笔记本实测](results/notebook-lan-20261127.json)

## 云端运行与恢复

服务目录为 `/srv/deskstream-cloud`，Compose 项目名为 `deskstream-cloud`。现有 Nginx 使用独立的 `link.namichong.com` 站点，将 HTTPS/WSS 转发到 `deskstream-signal-upstream:8787`。信令的宿主诊断端口只绑定 `127.0.0.1:18787`。coturn 以 `nobody` 运行，两个容器均使用 `cap_drop: ALL` 和 `no-new-privileges`。从 Windows 公网客户端实测 HTTPS 健康端点返回 200，并收到了 UDP 和 TCP 两个传输上的有效 STUN 回复。[网络与容器证据](results/cloud-deployment-20261125.json)

Linux 0.1.2 发行包内含独立部署和复用 Nginx 两种配置。完成 SHA-256 校验后，在空目录解包并验证了信令启动、数据库备份和恢复。包内站点模板填入现网域名和证书路径后，在现有 Nginx 1.31.9 容器中通过了独立配置语法检查。[发行包与验证结果](results/cloud-deployment-20261125.json)

服务器保留了仅 root 可读写的 SQLite 快照 `/srv/deskstream-cloud/backups/deskstream-20261125T080135Z.sqlite3`。另一次在线快照已恢复到离线隔离容器，账号登录成功，重置后旧密码返回 401。正式数据卷持续提供服务。迁移时还需妥善保管 `/srv/deskstream-cloud/config/` 中的 TURN 共享密钥。[恢复记录](results/cloud-deployment-20261125.json) · [复建现有 Nginx 下的双容器部署](../deploy/existing-nginx/README.md)

## 工单核对

公网强制 TURN、默认 ICE 所选路径以及云端数据库备份回读的环境和结果见[公网部署实测](results/cloud-deployment-20261125.json)。跨 NAT 直连需要位于两个独立网络的 Windows 端点。公网 4K 门槛为可用视频带宽至少 100 Mbps、RTT 不高于 40 ms、丢包不超过 0.1%，在这些条件下连续播放 10 分钟，平均实际显示至少 58 fps，输入到可见画面的 P95 不超过 180 ms。[项目规格](../.scratch/windows-remote/spec.md)

| 工单 | 已验证 | 仍待完成 |
| --- | --- | --- |
| [01 双端启动](../.scratch/windows-remote/issues/01.md) | 单机双窗口以不同身份和收件目录运行。此前物理主控和 Win11 客机均打开安装版 GUI 并上线。[双端启动记录](windows-vm-acceptance.md) | 已满足该工单的双实例启动条件。 |
| [02 账号与授权](../.scratch/windows-remote/issues/02.md) | 管理员账号管理、跨账号拒绝和撤销由集成测试覆盖。本轮撤销一端后，在途传输结束，再次建连被拒绝。[工作区和双进程回归](results/cloud-local-regression-20261125.json) | 两台独立 Windows 安装端通过正常界面复核活动会话撤销和拒绝重连。 |
| [03 桌面播放](../.scratch/windows-remote/issues/03.md) | 物理双机通过公网中继实际显示 720p 桌面，60.333 秒内平均 18.73 fps。[物理机记录](results/physical-pair-20261125.json) 物理机曾从真实桌面读取 26 个动态编号。同机合成 4K 画面在 600.375 秒内平均呈现 59.999 fps。[编号实测](results/compatibility-windows.json) · [4K 长测](results/4k-release.json) | 正式安装入口复现、动态桌面长时播放及异机达标。早期客机第五次连接持续约 60 秒，主控收到 0 个 offer、0 个媒体包。升级后的客机独立查询 GStreamer 插件和运行纯内存 H.264 管线也超时，具体阻塞点未知。[第五次会话摘要](results/cloud-local-regression-20261125.json) |
| [04 键鼠和虚拟键盘](../.scratch/windows-remote/issues/04.md) | Windows 消息窗口验证组合键、侧键、滚轮、黑边映射和失焦释放。本轮按键由被控侧隔离输入处理器接收。[输入探针](checks-test-session.md) · [本轮回归](results/cloud-local-regression-20261125.json) | 在独立被控桌面的前台应用核对落点、多 DPI、双击、拖拽、虚拟键盘输入和掉线释放。 |
| [05 系统声音](../.scratch/windows-remote/issues/05.md) | 过往 WASAPI 回环和 Opus 传输已验证。中继实测有非静音样本和静音恢复。本轮两条链路均收到实验音源。[音频记录](acceptance.md) · [中继媒体](results/wsl-lab-native.json) | 在独立被控机播放系统声音，主控核对扬声器播放、重连及音画同步。 |
| [06 文本剪贴板](../.scratch/windows-remote/issues/06.md) | 两个隔离剪贴板通过真实数据通道双向收发中文、多行和 emoji。[本轮回归](results/cloud-local-regression-20261125.json) | 两个 Windows 系统剪贴板的实际复制粘贴，以及安全桌面期间暂停同步。 |
| [07 服务与安全桌面](../.scratch/windows-remote/issues/07.md) | 服务心跳及专用凭据通过测试。安装客机服务可运行，当前代理在解锁后的普通桌面接受操作。[服务与客机实测](windows-vm-acceptance.md) | **缺少实现。** 远程首次登录、解锁和 UAC 操作尚未打通。采用第三方组件的方案仍需让 DeskStream 撤销权限时终止已建立的连接。 |
| [08 屏幕和分辨率](../.scratch/windows-remote/issues/08.md) | 实机枚举双屏模式，切换采集到竖屏，原显示拓扑通过 Windows 验证。本轮隔离切屏后新会话收到画面。[显示记录](acceptance.md) · [本轮回归](results/cloud-local-regression-20261125.json) | 专用 Windows 桌面实际改变分辨率，检查像素命中及结束后的显示布局。 |
| [09 防窥和锁屏](../.scratch/windows-remote/issues/09.md) | 看护进程、15 秒重连宽限以及确认锁定后恢复的逻辑有测试。历史三次会话结束后实际看到客机锁屏。[状态机与现场记录](windows-vm-acceptance.md) | 在具备签名虚拟显示驱动的物理被控机上观察所有面板遮蔽、远端有画面、热键取回及崩溃恢复的时序。 |
| [10 公网直连与中继](../.scratch/windows-remote/issues/10.md) | 本轮同机默认 ICE 实选 LAN，强制走 WSL coturn 时实选 relay，后者分辨率为 1280×720。两台物理电脑在优先直连设置下实际选择公网中继并显示视频。[物理机中继](results/physical-pair-20261125.json)[本地两条路径](results/cloud-local-regression-20261125.json) · [公网会话](results/cloud-deployment-20261125.json) | 两条独立网络跨 NAT 直连和上述直连条件下的公网性能门槛。 |
| [11 双向文件](../.scratch/windows-remote/issues/11.md) | 两条本地测试链路均同时互传 442,541 和 479,405 字节文件，按方向比对 SHA-256，完成重传、取消和撤销清理。限额中继传文件时，20 次控制命令到隔离输入处理器的 P95 为 11.53 ms。[本轮文件结果](results/cloud-local-regression-20261125.json) | 双机通过正式文件选择器发送和接收，在弱网负载下测量键鼠操作到画面的延迟。 |
| [12 安装与部署](../.scratch/windows-remote/issues/12.md) | 已在干净 Win11 客机测试 0.1.1 安装与卸载，正式安装后升级至 0.1.2，确认注册版本、文件哈希和服务状态。云端部署及备份回读单独记录。[Windows 安装](windows-vm-acceptance.md) · [云端部署与备份](results/cloud-deployment-20261125.json) | 实测可选驱动和开机后的桌面切换，收齐安装回执并在完成一次双机工作流后验证最终卸载。 |
| [13 总联调](../.scratch/windows-remote/issues/13.md) | 本轮两条隔离链路都在信令重启后恢复媒体，直连耗时 5.99 秒，限额 WSL TURN 耗时 4.77 秒。此前安装包也通过双进程办公流程。[本轮回归](results/cloud-local-regression-20261125.json) · [安装载荷实测](results/package-session-0.1.2.json) | 正式安装入口的完整桌面操作链、工单 07、实体防窥及公网性能仍待总验收。 |

Windows 工作区全功能测试通过 49 项，失败 0 项，默认跳过 3 个现场探针。Release 构建、格式、严格 Clippy、7 项报告校验测试和 4 个离线 PowerShell 回归脚本均通过。本轮媒体采样得到的 114 帧（LAN）和 5 帧（WSL TURN）是无窗口接收端的视频 sink 计数。先前 Win11 客机的系统盘和交换盘已删除，最终回执显示客机关机，剩余硬盘和检查点均为 0。物理被控机已登录、允许被控，且已运行上面的本地媒体探针。后续物理双机诊断版会话已收到画面。[本轮回归与清理回执摘要](results/cloud-local-regression-20261125.json)
