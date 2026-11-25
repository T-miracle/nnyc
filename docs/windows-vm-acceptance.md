# 2026-11-25 Windows 虚拟机验收

宿主只作主控。微软官方简体中文 Windows 11 x64 ISO 已下载到 `%LOCALAPPDATA%\DeskStream-Lab\media\Windows11-zhCN-x64-B795B52D598B.iso`，文件大小为 9,112,440,832 字节，SHA-256 为 `B795B52D598BF8FDEA5975844731F4A50C5713876CEFC513884354272B023AF0`。[微软下载及校验页](https://www.microsoft.com/zh-cn/software-download/windows11)

**重启后实测**　宿主于 08:50 重启，Hyper-V 管理模块可用，VMMS 正在运行。已创建二代客机 `DeskStream-Win11-Test`，VM ID 为 `150328ad-2c16-45ec-ba73-5889f5adcc4e`。启动时读取到 Secure Boot 为 On、vTPM 为 True；08:58 在管理员 VMConnect 窗口看到简体中文 Windows 11 安装语言页。普通权限的 VMConnect 按名称查找这台客机时返回访问被拒绝。

**宿主与中继**　0.1.1 控制端已正式安装在宿主，安装进程返回 0，客户端 EXE 哈希与发行输入一致，宿主没有注册被控服务。Ubuntu 原生中继已恢复。宿主使用当前用户证书存储及实验域名，通过内部网关 `192.168.247.1:18443` 得到 HTTP 200、TLS 校验结果 0。安装后的客户端用实验账号完成登录并建立 WSS。账号预置使用正式二进制的控制台入口，图形界面随后使用同一份 DPAPI 身份，以仅主控模式启动。客机内的登录和真实控制会话须分别记录。[客机操作步骤](../scripts/lab/windows-guest.md)

**客机系统安装**　09:09 管理员授权生效。核对 VM ID、单一 100 GiB 动态 VHDX、无快照及 RAW 空盘后，选择官方镜像索引 4（Windows 11 专业版）。09:11:09 DISM 报告 100% 并成功结束，BCDBoot 成功创建客机 UEFI 启动文件。脚本检查了客机 EFI 分区中的 BCD、默认启动文件和 Windows 分区中的首次设置程序。09:11:14 客机以 VHDX 为首选启动设备重新启动，随后在 VMConnect 中看到 Windows 正在启动服务。

**首次开机实测**　客户机完成 Windows 首次设置。遇到登录壁纸未显示凭据框后，操作员成功进入桌面，VMConnect 中可见客机桌面和回收站。此时宿主安装版仍以仅主控模式运行，宿主通过实验网关访问 HTTPS 健康端点得到 200。双端桌面串流需要客机安装、绑定并允许被控后再测。

**安装介质投递**　10:37 已保存干净检查点。Hyper-V 复制首个文件时返回“设备未就绪” `0x800710DF`，回执中成功复制的文件数为 0。改用只读数据光盘后，已回读核对卷标 DESKSTREAM 和全部 14 个文件。10:41 Hyper-V 报告客机的 SCSI 0、位置 2 已挂载该 ISO，SHA-256 为 `3C00ECD8983245ADD862AD675965F47842E499BB0D0A26568A000ECBB68014E8`。安装验收取客机内的安装记录。[光盘启动步骤](../scripts/lab/windows-guest.md#从数据光盘恢复投递)

**客机安装与启动**　10:42 在客机「此电脑」中看到 `E:` 的 DESKSTREAM 光盘并启动了根目录命令脚本。客机安装窗口确认文件校验完成，实际 HTTPS 健康响应是 `{"status":"ok"}`。10:44 VMConnect 已显示安装版 DeskStream「登录设备账号」窗口，默认设备名为 `TEST-NANA`。启动器只在安装验收和正式服务检查成功退出后启动这个 GUI。客机内的逐阶段日志尚未导出，首次双端登录、授权和出图仍待记录。

| 工单 | 已取得的证据 | 仍需验证或开发 |
|---|---|---|
| 01 启动 | Release 客户端、独立配置和 Ubuntu 实例可启动。主控专用模式拒绝入站控制 | Win11 安装后用两个正常桌面入口启动 |
| 02 账号设备 | Windows 测试端经 Caddy HTTPS 登录，在 Linux 绑定不同身份，通过鉴权 WSS 协商。已有跨账号、撤销测试 | 两个安装客户端的登录、发现及删除设备 |
| 03 桌面视频 | 物理机真实 3840×2160 桌面经 GDI、x264、WebRTC、avdec_h264 在原生窗口呈现，5.047 秒平均 20.21 fps。另一次从解码像素读到 26 个编号，均与测试窗绘制记录匹配 | 客机桌面动态编号与宿主 GUI 对照。独立记录客机是否有硬编 |
| 04 输入 | 原有输入映射和释放测试通过。隔离输入处理器已通过真实中继收到鼠标、滚轮消息 | 从主控窗口操作客机测试窗，核对实际坐标、按键、拖拽、侧键、失焦和断线释放 |
| 05 音频 | Ubuntu 中继链路收到非静音测试音，验证静音和恢复。已有 Windows 系统声音回环采集记录 | 客机内播放已知测试音，在宿主检查实际播放、重连及音画同步 |
| 06 剪贴板 | 两端隔离剪贴板双向协议通过 | 两个 Windows 桌面真实复制中文及换行，并观察安全桌面暂停 |
| 07 服务与安全桌面 | 现有服务能报告开机状态，在用户普通桌面启动代理。已核对可选上游客户端签名 | **缺少实现**。首次登录、解锁、UAC 和已建立第三方连接跟随 DeskStream 撤销均未打通 |
| 08 显示 | 已有双屏枚举、切屏和拓扑验证。软件路径验证了改变串流档位时保持原桌面尺寸 | 客机切换实际桌面模式、映射鼠标、退出恢复 |
| 09 防窥与锁屏 | 已有状态机、15 秒重连、恢复次序及签名检测测试 | 客机实际锁屏、热键、驱动掉线、崩溃恢复。验证实体面板是否露出桌面还需物理被控机 |
| 10 直连与中继 | Ubuntu 原生信令实际转发两端媒体的 SDP 和 ICE。双方选中的候选对均为 relay，1280×720，中继上收到了呈现帧。既有本机直连测试通过 | 两个安装客户端各走一次直连和强制中继。跨 NAT、公网 4K60 另测 |
| 11 文件 | 真实 Ubuntu coturn 上两端隔离客户端双向哈希、取消、重传及重连通过 | 客机与宿主经正式文件选择器互传，核对各自接收目录及低带宽输入 |
| 12 安装与运维 | 0.1.1 在干净 Win11 客机走完默认安装／卸载、被控服务安装／卸载，再正式安装，已打开被控端 GUI。Ubuntu 服务可停、启和健康检查 | 导出客机安装记录，实测开机与可选驱动，完成双端流程后验证最终卸载 |
| 13 总联调 | 源码、介质、虚拟机准备工具、双端会话测量和分项报告已有对应入口 | 整个安装后操作链、现场防窥和公网性能均未通过总验收 |

## 复跑双端会话

1. 按 [Win11 客机步骤](../scripts/lab/windows-guest.md) 创建独立客机，在基本控制台完成 Windows 安装并保存干净检查点。按 [Ubuntu 中继步骤](../scripts/lab/WSL.md) 启动服务、配置两个端点并验证 HTTPS。
2. 在干净客机内运行 `packaging/test-install-vm.ps1 -Installer <安装包路径> -RunInDisposableVm`，记录完整安装和卸载结果。随后在客机正式安装应用和可选服务。物理主控仅运行客户端。
3. 先关闭同一配置已经打开的客户端。在宿主运行 `scripts/lab/Start-GuiMeasurement.ps1 -Role Viewer`，客机运行同一脚本加 `-Role Guest`。使用同一个实验账号登录。只在客机允许被控。每次启动时脚本会显示新的 JSONL 路径。
4. 客机运行 `scripts/desktop-probe.ps1`。主控从设备列表连接客机，观察动态编号，操作鼠标、物理及虚拟键盘并保留客机探针记录。分别双向复制测试文本、发送已知文件，两端用 `Get-FileHash` 核对。客机开启测试音，主控检查实际扬声器和静音，再切换显示模式。单次测量保留至少 15 秒稳定画面。
5. 主控结束连接后通过基本控制台确认客机锁屏，再通过正常 Windows 认证恢复桌面。在两端的本机设置中开启仅中继，重连后重复。连接中撤销设备，记录当前会话终止和旧设备再次连接被拒绝的实际结果。
6. 关闭客机客户端，在宿主使用 `scripts/lab/Collect-GuestSession.ps1 -GuestCredential (Get-Credential) -ReportName <客机报告文件名> -OutputDirectory .local/evidence`。此命令通过 PowerShell Direct 从指定 VM 复制报告，写入 VM ID 和 SHA-256 回执。在 Python 3.11+ 运行 `python scripts/lab/check_session.py <复制的客机报告> <宿主主控报告> --route direct`，用 `--route relay` 复查中继。程序核对回执、同一会话、相互绑定的设备编号、两端路径及持续增长的呈现帧。双方使用同步的 Windows 时钟。听感、物理遮屏、实际文字、输入和文件哈希需要各自的现场证据。

## 工单 07 的第三方组件评估

已从 RustDesk 官方 1.5.3 release 下载 x64 MSI。SHA-256 为 `27f6bfb48a93d524860dd7f4a79e349be14b6dc71295746cf132a060ba4869c8`，与发行清单一致。本机 Authenticode 结果为 `Valid`，签名主体为 `PURSLANE`。程序未安装到宿主。[官方 1.5.3 发行页](https://github.com/rustdesk/rustdesk/releases/tag/1.5.3)

RustDesk 的 OSS 文档列出 ID 服务和独立中继服务，将管理 API、设备管理和集中访问控制列在 Pro 产品中。本次查阅的公开 OSS 接口未提供把 **DeskStream 的设备授权、已建立连接的强制终止、拒绝旧连接** 一起绑定的机制。因此本版仍使用普通 Windows 桌面代理，界面在安全桌面暂停远程操作。该工单需要实现可撤销的授权集成，并在客机重启、锁屏和 UAC 切换时实测。[OSS 服务范围](https://rustdesk.com/docs/en/self-host/rustdesk-server-oss/) · [上游访问控制](https://rustdesk.com/docs/en/self-host/rustdesk-server-pro/permissions/)

Windows 工作区测试通过 43 项，3 项现场探针默认跳过。严格 Clippy 检查通过。Linux 0.1.1 发行归档内的服务、SQLite 在线备份、重置密码与恢复设备绑定验证通过。Windows 安装载荷比对了三份 EXE，十个私有 GStreamer 元素可加载，登录窗口可见。安装载荷中继媒体短测的 3.016 秒内平均显示 23.54 fps，直连合成画面短测约 29.85 fps。这两次的端点都是同一宿主上的测试进程。

原始记录包括[真实桌面及光学编号](results/compatibility-windows.json)、[Linux WSS 与 TURN 媒体](results/wsl-lab-native.json)、[安装载荷中继](results/wsl-lab-packaged.json)、[直连](results/wsl-lab-direct.json)、[中继上的办公流程](results/wsl-lab-session.json)和[安装载荷办公流程](results/package-session-0.1.1.json)。既有版本的记录见[项目验收记录](acceptance.md)。
