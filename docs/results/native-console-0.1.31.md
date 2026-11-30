# 0.1.31 内置登录屏身份核验修复

## 已确认的原因与修改

0.1.30 在实体 TMIRACLE 和主控机的临时服务夹具中均失败于普通客户端打开 SYSTEM 辅助进程的令牌。单纯授予进程查询权限和复制令牌时设置 DACL 没有解决安装后实际进程的跨账号核验。[OpenProcessToken 访问约束](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-openprocesstoken)

0.1.31 在连接后的命名管道句柄上读取 Windows 提供的所有者，要求为 SYSTEM，并保留对端 PID、已安装程序路径和活动实体会话校验。管道显式指定 `O:SY`，客户端仅有 I/O 与查询权限，不授予创建新管道实例、改所有者或改 DACL 权限。SYSTEM 服务仍检查客户端令牌 SID 是否等于当前 WTS 用户。普通客户端不再读取 SYSTEM 令牌。[命名管道权限](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights) · [GetSecurityInfo](https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-getsecurityinfo)

## 已运行验证

| 检查 | 结果 |
| --- | --- |
| 真实本机复现 | 0.1.30 已安装普通客户端 → 已安装 SYSTEM 服务，`--check-lock-console` 退出 1，`cannot verify console peer token` |
| 安装后的修复验证 | 0.1.31 在相同检查中退出 0，输出「Windows 会话通知已就绪，桌面已解锁」「内置 Windows 登录组件已就绪」 |
| 负向 IPC 测试 | 普通用户创建的真实管道不能通过 SYSTEM 所有者核验 |
| 相关回归 | 客户端和 Windows 主机共 83 项通过、9 项默认忽略；未重跑此前已记录失败的无关媒体鼠标图像测试 |
| 发布包校验 | 三个 EXE 与构建产物哈希一致，无 TightVNC，原生会话通知和实际 H.264 硬解通过 |
| 两轴代码审查 | 身份核验改动的规范及规格审查均无可执行缺陷；审查不替代实机验收 |
| 主控升级 | 13:26 完成，仅主控角色，无需重启；临时测试服务已停止并删除 |
| TMIRACLE 登录页与 PIN | 有条件通过：操作者先在笔记本本地 Enter 显示 PIN 页，再在主控亲自输入 PIN，原会话恢复普通桌面；仅停在锁屏壁纸仍失败，见下文 |

本机夹具不锁屏、不采集登录图像，服务为手动启动且只用于身份检查，完成后移除。已安装的仅主控标记在整个检查中保持为 1。原始日志为 `.local/native-console-030-identity.{stdout,stderr}`、`.local/native-console-031-identity.{stdout,stderr}`、`.local/native-console-031-{tests,build,package}.log`。

安装包：`dist/native-console/DeskStream-0.1.31-windows-x64.exe`，43,175,540 字节，SHA-256 `9ee2f532a1a47d897a1a145a6b62f93d6e2739936b6358f9ef07f4f983c5325c`。主控实测日志：`%LOCALAPPDATA%\DeskStream-Diagnostics\viewer-native031-physical-20261129-132701.jsonl`。

本次继续验证已登录实体用户锁定后远程显示 Windows 登录页并手动解锁。首次开机、注销后的无人值守登录以及 UAC 仍不在已验收范围内。

## 实体双机结果

13:27 LocalSend 接收历史确认 TMIRACLE 收到 43.2 MB 的 0.1.31，用户随后确认完整安装。主控会话 `2d68e075-c904-44a7-9124-0475caa4f9b6` 直连原笔记本设备，普通桌面为 1920 × 1080。

锁定后主控收到并绘制 1 帧，随后界面报「Windows 已返回普通桌面」，而 WTS 仍为 `locked`。重新读取仍失败。用户在笔记本本地 Enter 切到 PIN 页后，主控重新读取成功，实际绘制 1920 × 1080 登录画面。用户明确确认从台式机远程窗口输入 PIN 并回到原桌面；同一会话累计 85 个登录页绘制回执，随后 `interactive`、`control_ready=true`，普通桌面帧数继续增长。没有使用 TightVNC。

所以本版本证明了原生 PIN 输入及同会话恢复，但尚未满足从锁屏壁纸开始完全远程操作。元数据断言 `scripts/lab/native-console/Assert-LoginFlow.ps1` 对该会话返回失败：首个可见登录画面延迟 66,643 ms，超过 10 秒门槛。下一版修复 LockApp 位于 Default 桌面时的误判。
