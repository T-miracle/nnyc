# 0.1.32 锁屏壁纸与 PIN 页切换

0.1.31 已证明原生组件能回传真实 PIN 页、转发操作者手动输入，并恢复同一个实体桌面，但仍要求笔记本本地 Enter。失败点是只接受名为 Winlogon 的输入桌面；Windows 的 LockApp 可以在 Default 桌面显示而 WTS 仍报告锁定。CrossDesk 参考源码明确区分锁屏壁纸与凭据界面的桌面选择：[交互桌面判断](https://github.com/kunkundi/crossdesk/blob/26b565039504257fd255b472b9fb8fd6cb685403/apps/desktop/src/platform/windows/service/interactive_desktop.h)。

0.1.32 使用 Windows 当前输入桌面，同时在采集前后、输入前和调用 SendInput 前要求当前实体会话确实处于 WTS Locked。UOI_IO、安装身份、用户 SID、布局及实际绘制回执检查保持。解锁后的 Default 和 UAC 不因此成为原生锁屏采集对象。源码为独立 Rust 实现，没有引入 CrossDesk 二进制或 TightVNC。

复现断言命令：

```powershell
./scripts/lab/native-console/Assert-LoginFlow.ps1 -Report "$env:LOCALAPPDATA/DeskStream-Diagnostics/viewer-native031-physical-20261129-132701.jsonl" -Session 2d68e075-c904-44a7-9124-0475caa4f9b6 -RequireUnlock
```

修复前真实会话返回 `FAIL: login picture appeared after 66643 ms (limit 10000 ms)`。该断言只读取现有 GUI 元数据，不记录图像、按键或 PIN；检查实际登录页绘制、持续可见及解锁后同会话画面递增。源数据存在不代表人工操作已验收，仍须操作者确认远程手动 PIN。

相关客户端与 Windows 服务 83 项回归通过、9 项默认忽略。发布构建及安装包解包、哈希、原生会话通知和实际 H.264 硬解校验通过。两轴审查未发现这次 Rust 变更的可执行缺陷；验收脚本的空白结束边界、持续冻结及冻结后恢复边界漏检已修复，并用内存序列复核拒绝异常、接受正常心跳。

安装包为 `dist/native-console/DeskStream-0.1.32-windows-x64.exe`，43,176,092 字节，SHA-256 `7c5877b83e217631330974271be0ab9c5948b10198afdef75a7498eebd0b19fa`。13:40 在笔记本实际远程画面确认 LocalSend 接收完成，保存于 `C:\Users\22758\Downloads`。主控在 13:40 完成仅主控安装，无需重启，三个已安装 EXE 与构建产物哈希一致。操作者确认笔记本完整安装 0.1.32，并停在锁屏壁纸、没有本地 Enter。

## 实体双机通过

2026-11-29 13:41–13:42（北京时间），主控直接连接已经锁定、停在壁纸页的 TMIRACLE，建立新会话 `60531ea1-6b27-4363-ae76-3cb0d54a73e8`。对端设备仍为原笔记本，实际路径为 `direct`。主控实际窗口正常显示完整的 1920 × 1080 锁屏壁纸。

从连接接受到首个登录页可见采样为 2,866 ms；从首个 `locked` 采样到该画面为 1,012 ms。锁定期间连续 41 个采样保持原生画面，最后一个锁定采样累计 150 次绘制回执，没有超过 5 秒的空白或停止回执。

操作者明确确认「全程通过主控操作，已回到原桌面」：笔记本没有本地 Enter 或 PIN 操作，使用台式机远程窗口从壁纸进入 Windows PIN 页并手动解锁。随后仍在同一会话中收到 `interactive` 与 `control_ready=true`，恢复 1920 × 1080 普通桌面，绘制帧数从 2 继续增长至 1,351。只有一次连接接受、一次数据通道打开，没有重新拨号。此次已移除 TightVNC，使用安装包内 Rust 服务及辅助进程。

`Assert-LoginFlow.ps1 -RequireUnlock` 对本次会话返回 PASS；同一断言对 0.1.31 失败会话仍为 FAIL。用户确认补充了元数据无法单独证明的手动输入来源。

主控元数据报告为 `%LOCALAPPDATA%\DeskStream-Diagnostics\viewer-native032-physical-20261129-134050.jsonl`，摘录见 [physical.json](native-console-0.1.32-physical.json)。不保存 PIN 或登录页图片。

本次通过的是已登录实体用户的锁屏、远程手动认证和同桌面恢复。首次开机、注销后的无人值守登录以及未锁定状态的 UAC 操作仍未完成，工单 07 不能整体标为完成。0.1.32 的「已有连接后锁屏」没有另起一轮重复验收；该路径在 0.1.31 中验证了登录页输入和恢复，但当时壁纸页需本地 Enter。
