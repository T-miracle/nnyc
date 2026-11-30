# Windows x64 安装包

安装程序将客户端、媒体进程和服务程序放入固定的 `%ProgramFiles%\DeskStream`。原生编解码 DLL 与媒体 EXE 安装在同一目录。安装程序检查 Microsoft Visual C++ x64 运行库版本，需要时运行包内经过校验的微软安装程序。开始菜单的 **NN远程** 快捷方式启动图形界面。

从 0.1.40 起，程序、安装器和 Windows 文件属性使用 **NN远程** 名称与用户提供的透明图标。`crates/client/assets/app-icon.png` 保留原图，运行 `./packaging/icon.ps1` 可重新生成多尺寸 Windows ICO。升级沿用原有安装标识、服务名和数据目录，安装时将原有开始菜单快捷方式替换为新名称。

0.1.30 完整安装包含 Windows 被控服务、内置登录屏组件和防窥显示驱动。服务随完整安装自动启用，登录屏组件通过本机命名管道与已认证的 DeskStream 会话连接。「设置 → 检查 Windows 锁屏状态」可以检查组件身份与连通性。选择「仅主控」适用于发起连接的电脑。

登录屏采集和输入使用 DeskStream 自身的 Rust 组件，主控显示 Windows 原有登录页，用户手动输入 PIN 后由 Windows 完成认证。具体实测状态见[0.1.30 验收记录](../docs/results/native-console-0.1.30.md)。切换为仅主控或卸载 DeskStream 时，清理程序会核验早期安装登记、产品版本和本机专用配置，独立安装的 VNC 由其管理员维护。

完整安装优先复用已启用的独立签名虚拟屏。需要新建时，Windows 会多出一个扩展显示器，安装器核对原有屏幕的位置和主屏身份。防窥由被控用户自行打开。随包提供的 USB Mobile Monitor Virtual Display 来自 Amyuni Technologies，原始许可证允许供应商显示广告。原始许可见安装目录下 `components/display/usbmmidd_v2.zip`。[Amyuni](https://www.amyuni.com/)

默认关闭后台服务选项。勾选后，安装程序注册并启动 `DeskStreamHost`，在已登录的控制台用户会话内运行被控程序。用户需登录 DeskStream、绑定设备并启用被控。卸载时移除本安装注册的服务和防窥设备。

安装完成页有「检测防窥驱动」按钮，点击后只读检查活动的独立虚拟显示器及其驱动目录签名。检测结果不会改变显示配置或影响安装完成，在 DeskStream 中也可以重新检测。

首次安装时，安装程序为 `%ProgramFiles%\DeskStream\desk-media.exe` 设置入站规则。默认阻止各网络配置文件的入站连接，部分直连路径会受限，可通过已配置的 TURN 中继连接。勾选「允许专用和域网络内的同子网设备通过 UDP 直连」后，公共网络仍阻止入站，专用和域网络阻止入站 TCP，并允许本地子网的入站 UDP。其余流量遵循 Windows 现有策略。安装器不会修改出站规则或系统通知设置。

安装程序分别检查公共、专用和域网络中的 TCP 与 UDP。某个组合已有该程序的用户或管理员入站规则时，安装程序保留该组合的原有范围，并为其余组合设置策略。例如已有公共网络 TCP、UDP 规则时，安装程序仍会处理专用和域网络。升级可重新选择局域网 UDP 选项，卸载时移除本安装器创建且仍与定义一致的规则。从下载、解包或开发目录运行的二进制具有不同的程序路径。

## 构建

构建机需要 Windows x64、MSVC、Rust、PowerShell 7 和 innounp。先按[媒体说明](../crates/media/README.md)准备原生 H.264 SDK。安装器、语言文件和离线 Visual C++ 运行库下载后按 SHA-256 验证。

```powershell
.\packaging\build.ps1 -Release
```

发行版生成 `dist\NN远程-0.1.40-windows-x64.exe` 和同名 `.sha256`。去掉 `-Release` 会生成带 `-debug` 后缀的测试安装包。已有同配置的最终二进制时可传入 `-UseExistingBinaries -BinaryDir C:\build\release`。本地生成的应用安装包未签名。

打包器收录指定的编解码 DLL 和许可文本，同时输出同版本 FFmpeg 对应源代码压缩包。源码包与安装程序分开分发。

Windows 和 Linux 发行包均带有 `THIRD-PARTY-RUST.txt` 依赖索引及 `THIRD-PARTY-RUST.zip` 上游许可原文。开发机已缓存锁定版本的 crates 时，可运行 `python packaging/rust_licenses.py --offline --check` 复核这两个文件；修改依赖后运行 `python packaging/rust_licenses.py` 更新。

## 验证

安装包检查会解包到临时目录，逐个比较三个 EXE 的 SHA-256，隔离开发机 PATH，检查原生 DLL 并实际解码一帧 H.264。需要双端联调时，指定同一版本的正式安装目录及回环信令程序。脚本先检查媒体程序实际路径的有效防火墙策略，再启动会话。

```powershell
cargo build --locked --release -p desk-signal
.\packaging\verify.ps1 -Installer .\dist\NN远程-0.1.40-windows-x64.exe -BinaryDir .\target\release
.\packaging\verify.ps1 -Installer .\dist\NN远程-0.1.40-windows-x64.exe -BinaryDir .\target\release -SessionBinaryDir "$env:ProgramFiles\DeskStream" -Signal .\target\release\desk-signal.exe -Python python -Report .\target\package-session.json
```

应用的联调模式使用隔离的键盘、剪贴板和锁屏处理。真实服务安装、重启、物理锁屏和虚拟显示器切换需要在单独的 Windows 测试机验收。

离线检查会创建原生 libwebrtc 工厂、验证 H.264 解码，并确认旧的网络插件已从发行包移除。双端联调同时检查双方实际协商了 KCP/RS。

### 干净 Windows 虚拟机中的安装与卸载

在专用于测试的 Windows 10 1809 或更新版本的 x64 虚拟机中创建快照。将安装包、相邻的 `.exe.sha256` 和 `test-install-vm.ps1` 复制到虚拟机中的同一目录，在已登录的桌面中打开管理员 64 位 PowerShell。第一条命令只检查环境和哈希；第二条才会实际安装和卸载软件。

```powershell
.\test-install-vm.ps1 -Installer .\DeskStream-0.1.2-windows-x64.exe
.\test-install-vm.ps1 -Installer .\DeskStream-0.1.2-windows-x64.exe -RunInDisposableVm
```

脚本先按默认选项安装，检查可执行文件、运行库、开始菜单和卸载项，确认客户端模式未注册服务，然后卸载。第二次安装勾选被控服务，验证 `DeskStreamHost` 的映像路径、自动启动、LocalSystem 账户和正在运行状态。随后用回环地址和合成设备通过安装目录内的 `desk-service --enroll-status` 写入开机状态配置；卸载后检查服务、配置、快捷方式、卸载项和应用目录内的所有 EXE 均已移除。日志和成功后的 `result.json` 位于输出的临时证据目录。可还原虚拟机快照移除共用的 VC++ 运行库等环境变更。

干净 Win11 客机已完成 0.1.1 默认安装、服务安装与卸载，并在正式安装后升级到 0.1.2。首次安装的逐阶段回执尚未收齐。[Windows 安装与升级实测](../docs/windows-vm-acceptance.md)

## 0.1.2 发行验收

Windows x64 安装包大小为 134,812,235 字节，SHA-256 为 `b7760d996ec5835a2ad45cbb8100e3c455e44c490d856652b1a8106cebdce26e`。从安装包解出的两个进程已通过 WSL TURN 互传音视频和文件。公网合成测试和真实 Windows 双机进度另行记录。[安装载荷实测](../docs/results/package-session-0.1.2.json) · [公网工单验收](../docs/cloud-acceptance-2026-11-25.md)

## 0.1.1 发行验收

Windows Release 安装包为 134,838,515 字节，SHA-256 为 `63f973662a080436256cd3340da9ce94823f19273e234861f2c2efac8f985d89`。解包验证比对了三个发布程序、许可文件和十个私有 GStreamer 元素。UI Automation 在解包客户端识别了登录控件。这份安装载荷的隔离双端传输、撤销和重连结果记录在 [0.1.1 安装载荷记录](../docs/results/package-session-0.1.1.json)。[双机验收进度](../docs/windows-vm-acceptance.md)

## 0.1.0 发行验收

2026-11-25 生成的 Windows Release 安装包为 134821573 字节，SHA-256 为 `f238cdd8dad9f7b73c0bbbe9003d6b451ecf98fe75822763fbe9b3ed521bdd60`。三个程序与最终 release 二进制逐个一致，内附两份 Rust 许可文件与发布输入的 SHA-256 一致。七个私有 GStreamer 元素均成功加载，防窥驱动检查在当前显示配置下返回 2。真实图形窗口标题为「DeskStream · 远程桌面」，Windows UI Automation 识别出五个登录控件。

从同一份解包内容启动两端，控制端收到了 1920×1080 的 81 帧和 138 个音频缓冲区。切换测试显示器后，两端建立了新授权会话，控制端使用新解码器显示帧，再次握手后接受输入。控制通道关闭时立即清除控制权限的独立回归测试也已通过。

双向剪贴板、双向文件 SHA-256、手动取消、禁用被控后的拒绝、传输期间撤销设备均通过。重启信令后的自动恢复耗时 5.25 秒，重新传输的 6291487 字节文件通过 SHA-256 校验。
