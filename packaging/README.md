# Windows x64 安装包

安装程序将客户端、媒体进程和服务程序放入固定的 `%ProgramFiles%\DeskStream`。GStreamer MSVC x64 1.28.9 随应用安装到 `gstreamer` 子目录。安装程序检查 Microsoft Visual C++ x64 运行库版本，需要时运行包内经过校验的微软安装程序。开始菜单的 DeskStream 快捷方式启动图形界面。

默认关闭后台服务选项。勾选后，安装程序注册并启动 `DeskStreamHost`，在已登录的控制台用户会话内运行被控程序。用户还需登录 DeskStream、绑定设备并启用被控。卸载时先停止并移除本安装注册的服务。防窥需要用户另行安装受支持的签名虚拟显示驱动。

安装完成页有「检测防窥驱动」按钮，点击后只读检查活动的独立虚拟显示器及其驱动目录签名。检测结果不会改变显示配置或影响安装完成，在 DeskStream 中也可以重新检测。

## 构建

构建机需要 Windows x64、MSVC、Rust、pkg-config、PowerShell 7 和 innounp 2.67.7 或兼容版本。脚本按 SHA-256 验证 GStreamer 官方安装程序、Inno Setup 6.7.3 和简体中文语言文件。首次构建会下载缺少的工具和 SDK 到本机缓存。已安装相同版本的开发 SDK 时，可传入 `-Sdk` 指定目录。GStreamer 官方安装程序还用于提取固定版本的 VC 运行库。[GStreamer Windows 发布说明](https://gstreamer.freedesktop.org/download/) · [Inno Setup 发布和验证](https://jrsoftware.org/inno-setup/downloads/verify)

```powershell
.\packaging\build.ps1 -Release
```

发行版生成 `dist\DeskStream-0.1.2-windows-x64.exe` 和同名 `.sha256`。去掉 `-Release` 会生成带 `-debug` 后缀的测试安装包。已有同配置的最终二进制时可传入 `-UseExistingBinaries -BinaryDir C:\build\release`。本地生成的应用安装包未签名。

Windows 和 Linux 发行包均带有 `THIRD-PARTY-RUST.txt` 依赖索引及 `THIRD-PARTY-RUST.zip` 上游许可原文。开发机已缓存锁定版本的 crates 时，可运行 `python packaging/rust_licenses.py --offline --check` 复核这两个文件；修改依赖后运行 `python packaging/rust_licenses.py` 更新。

## 验证

以下命令解包到临时目录，逐个比较三个 EXE 的 SHA-256，并在隔离的 PATH 和 GStreamer 缓存中检查 WebRTC、ICE、桌面采集、H.264、Opus、WASAPI 和进程内音频插件。随后运行提取出的客户端和无窗口媒体接收端。传入单独构建的信令程序后，还会在回环网络启动两个独立的设备配置，执行项目的会话测试。整个验证使用临时目录，不安装服务或驱动。

```powershell
cargo build --locked --release -p desk-signal
.\packaging\verify.ps1 -Installer .\dist\DeskStream-0.1.2-windows-x64.exe -BinaryDir .\target\release -Ui -Signal .\target\release\desk-signal.exe -Python python -Report .\target\package-session.json
```

应用的联调模式使用隔离的键盘、剪贴板和锁屏处理。真实服务安装、重启、物理锁屏和虚拟显示器切换需要在单独的 Windows 测试机验收。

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
