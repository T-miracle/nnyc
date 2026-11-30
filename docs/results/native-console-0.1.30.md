# 0.1.30 内置 Windows 登录屏

目标是从已安装的主控连接已经锁定的 TMIRACLE，显示 Windows 登录页，由操作者手动输入 PIN，回到原实体用户桌面。还覆盖已有连接后在笔记本锁屏的路径。

## 实现

`DeskStreamHost` 以本机系统服务运行，启动当前实体会话中的 `desk-service.exe --console-helper`。辅助进程的生命周期受 Windows Job Object 约束，服务退出或崩溃时结束。用户进程继续持有账号和已认证 WebRTC 连接，辅助进程只提供本地管道服务。

管道拒绝远程客户端，双方核对安装目录、进程会话和身份。组件只处理当前活动的 Winlogon 桌面。登录屏按物理坐标采集主显示器，防窥会话使用已经隔离的显示输出。画面按比例缩放至最多 1920 × 1200，通过既有加密会话发送内存 JPEG，等待主控实际绘制回执后开放输入。每次输入同时校验会话、布局和 Windows 当前桌面。

登录期间暂停普通桌面输入、文件和剪贴板。PIN 由用户在 Windows 登录页逐键输入，DeskStream 只转发完成的按键操作。诊断输出限于状态、分辨率、计数和网络路径。Windows 返回普通桌面后销毁登录屏通道并恢复硬件串流，待新画面确认后重新开放普通桌面操作。

架构参考 CrossDesk 固定提交 `26b565039504257fd255b472b9fb8fd6cb685403` 的 Windows 服务与会话辅助进程。DeskStream 的实现使用 Rust 和 Win32 API。上游代码许可为 GPL-3.0-only，发行包使用 DeskStream 自身的组件。[CrossDesk 服务源码](https://github.com/kunkundi/crossdesk/tree/26b565039504257fd255b472b9fb8fd6cb685403/apps/desktop/src/platform/windows/service) · [Microsoft CreateProcessAsUserW](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessasuserw)

## 验证进度

| 项目 | 当前记录 |
| --- | --- |
| Rust 类型检查与发布构建 | 通过，产物版本 `0.1.30` |
| 工作区回归 | 124 项通过、19 项默认忽略；另有 2 项旧鼠标绘图测试失败，见下文。CLI 调整后另行重跑客户端 54 项通过、3 项忽略 |
| 布局回执与输入门禁 | 回归通过，错误布局回执、首帧前输入及布局变化后旧输入均拒绝 |
| 资源和规格审查 | 已修复普通用户查询服务身份的权限、断线后立即停止组件、队列满时保留最新画面、副屏锁屏时改读主屏 |
| 安装包校验 | 解包哈希匹配，原生 Windows 通知注册成功，H.264 实际硬解 `d3d11va_h264`，包内无 TightVNC；未安装路径上的媒体网络门禁通过 |
| 本机安装 | 2026-11-29 13:04（北京时间）完成仅主控升级，无需重启；安装后的三个 EXE 与发布产物哈希一致，客户端报告 `0.1.30` |
| 安装包交付 | 13:10 通过 LocalSend 发送至操作者确认的「坚定的土豆」。从 TMIRACLE 的实际远程画面看到接收完成，保存目录 `C:\Users\22758\Downloads`；尚未在笔记本独立重算接收文件哈希 |
| 被控服务身份校验 | 待笔记本完整安装后实测；本机维持仅主控角色，不安装被控服务 |
| TMIRACLE 原生登录页显示 | 13:18 实测失败：锁定状态与原生通道已识别，但实际绘制 0 帧，界面报 `cannot verify console peer token`；修复与后续验收见 [0.1.31](native-console-0.1.31.md) |
| 操作者远程手动 PIN 解锁 | 待执行 |
| 解锁后同一会话恢复 | 待执行 |

首次开机登录、注销后无人值守接管以及 UAC 桌面操作仍需后续实现与验收。此次锁屏通道依赖已登录用户进程持有现有 DeskStream 设备身份。

## 安装产物与复现记录

- 安装包：`dist/native-console/DeskStream-0.1.30-windows-x64.exe`，43,172,015 字节。
- SHA-256：`67f77f818d3903b02c6845eee50f1b386e583a299269c92da072325c24a1baf0`。
- 发布构建使用仓库已有的 `.local/native-vc52` C++ 静态运行库，通过 `DESKSTREAM_NATIVE_STL_DIR` 指定。它与当前 libwebrtc 预编译库的工具链匹配。
- 两个未通过的既有测试为 `desktop_capture::gdi::tests::negotiated_standard_cursor_leaves_its_pixels_clean` 和 `desktop_capture::dxgi::tests::pointer_repaint_reuses_gpu_texture_and_erases_previous_cursor`。两项依赖当前 Windows 箭头光标并假定黑底上可检测到绘制像素。本机使用自定义 192 × 192 光标；未确认这是否为唯一原因，未修改媒体代码或把失败改标为通过。
- `--check-session-notifications` 仅检查原生 Windows 状态通知，供解包验证使用；安装后的 `--check-lock-console` 另外检查受信任本地组件身份，二者不能互相替代。
- 旧版 `0.1.29` 主控在点击文件选择器后退出。本次按操作者要求改用 LocalSend 将安装包发送到其确认的笔记本别名「坚定的土豆」，该退出问题尚未在新版定位或验证。

本轮诊断记录位于 `.local/native-console-030-{regression,client-final-tests,final-build,package}.log` 和 `.local/install-viewer-030-20261129-130444.log`。锁屏图像及 PIN 不写入这些日志。

本机升级后的 GUI 报告为 `%LOCALAPPDATA%\DeskStream-Diagnostics\viewer-native030-physical-20261129-130828.jsonl`。已与同一 TMIRACLE 建立直连，旧版被控端的普通桌面实际绘制为 1920 × 1080。此时笔记本仍未完成 0.1.30 安装，不能把这次普通桌面连接作为内置登录屏验收。

13:14 操作者确认笔记本完整安装 0.1.30，桌面已解锁且允许被控。主控重新建立会话 `8c8e27fb-3089-4c9b-b643-742d543f136b`，对端标识与前次一致。已验证直连和 1920 × 1080 普通桌面实际绘制，13:16 累计超过 3,200 帧。已请求操作者在笔记本锁屏；截至该次记录 Windows 仍为 `interactive`，原生登录页及 PIN 解锁尚未验收。阶段摘要位于 `.local/native-console-030-physical-stage.json`。

13:18 主控确认该会话保持直连且 `desktop_state=locked`、`lock_console_available=true`，但 `lock_painted_frames=0`、`lock_picture_presented=false`。实际窗口显示身份核验错误。在本机临时安装同一个 SYSTEM 服务后，以普通用户运行已安装客户端 `--check-lock-console`，稳定复现退出码 1 和同一错误；未在本机锁屏。13:26 前操作者在笔记本本地解锁，同一远程会话恢复 `interactive`、可操作画面及正常硬件串流。此轮没有远程输入 PIN，不能记为远程解锁成功。
