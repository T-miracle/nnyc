# Windows 11 被控测试机

在物理机上运行主控程序，在名为 `DeskStream-Win11-Test` 的 Hyper-V 二代虚拟机内运行被控程序。下列命令使用宿主机的 64 位 Windows PowerShell 5.1，从仓库根目录运行。

## 准备和启动

`windows-vm.ps1 -Action Status` 可以在普通终端运行。创建虚拟机需要 Windows 11 专业版等支持 Hyper-V 的系统、已启用的 Hyper-V 管理工具、运行中的 `vmms` 和管理员终端。安装 Hyper-V 可能需要安排宿主机重启。

在微软页面选择适用于 x64 的多版本 ISO，选择简体中文，生成 64 位下载链接。已有本地镜像时用 `-IsoPath`。校验脚本每次都从微软当前页面读取对应语言的 SHA-256，停止使用已被替换版本的镜像。[微软官方下载页](https://www.microsoft.com/zh-cn/software-download/windows11)

```powershell
.\scripts\lab\windows-vm.ps1 -Action Status
.\scripts\lab\windows-media.ps1
$media = .\scripts\lab\windows-media.ps1 -DownloadUri (Read-Host 'Microsoft HTTPS download URL')
# 或 $media = .\scripts\lab\windows-media.ps1 -IsoPath 'D:\Downloads\Windows11.iso'
.\scripts\lab\windows-vm.ps1 -Action Create -IsoPath $media.Path
Start-Process "$env:SystemRoot\System32\vmconnect.exe" -Verb RunAs -ArgumentList 'localhost','DeskStream-Win11-Test'
.\scripts\lab\windows-vm.ps1 -Action Start
```

如果 VMConnect 提示无权在 localhost 查找这台虚拟机，请关闭报错窗口，从上面的管理员入口打开同一台客机。若已经有标题含 `DeskStream-Win11-Test` 且能看到来宾桌面的连接窗口，直接使用它。

虚拟机配有 6 个 vCPU、8 GiB 内存、100 GiB 动态 VHDX、Secure Boot 和 vTPM。VMConnect 里使用基本会话，开机出现 DVD 启动提示时按键，按 Windows 安装程序完成许可、账户和首次登录。在来宾的 Windows 桌面中保持登录，便于进行桌面和输入实测。

虚拟机有两张网卡。`WindowsSetup` 连接 Hyper-V 默认交换机供安装阶段联网，`DeskStreamLab` 连接宿主机的 `DeskStream-Lab` 内部交换机。默认 IPv4 为宿主 `192.168.247.1` 和来宾 `192.168.247.2`，前缀长度 24。脚本在创建交换机前检查路由重叠。如有冲突，可在所有 Windows VM 脚本中统一传入空闲的 `-PrivateSubnet`，并向中继脚本传入相应的 `-Gateway` 和 `-Guest`。

## 从已登录的客机桌面启动验收

在宿主的管理员 Windows PowerShell 中，从仓库根目录运行下面的命令。发送脚本核对客机 ID、名称和专用网卡，保存干净检查点，再用 Hyper-V 把测试组件复制到客机。安装包、公开证书和脚本保存在来宾的受保护目录。桌面启动文件在复制结束时出现。[Hyper-V 文件复制](https://learn.microsoft.com/powershell/module/hyper-v/copy-vmfile)

```powershell
$relay = .\scripts\lab\Invoke-Relay.ps1 -Action Status | ConvertFrom-Json
$publicCa = Join-Path ('\\wsl.localhost\Ubuntu' + ($relay.state -replace '/', '\')) 'tls\ca.crt'
$run = New-Item -ItemType Directory -Path (Join-Path .local ('guest-desktop-' + [guid]::NewGuid()))
$vm = Get-VM -Name 'DeskStream-Win11-Test'
.\scripts\lab\Send-GuestLab.ps1 -VMId $vm.VMId -Installer .\dist\DeskStream-0.1.1-windows-x64.exe -CertificatePath $publicCa -CertificateSha256 $relay.ca_sha256 -ReceiptPath $run.FullName
```

1. 在客机普通 Windows 桌面双击 **Start-GuestLab.cmd**，确认客机内安装所需的 UAC。首次运行时保持窗口打开，等待安装验证完成和 DeskStream 登录窗口出现。
2. 在「账号服务」填写 `https://deskstream.test:18443`，用户名填 `vm-lab`，设备名可用 `Win11-Guest`。该实验账号的密码保存在宿主 WSL Ubuntu 的 `~/.local/share/deskstream-vm-lab/account.password`。
3. 在客机登录后点「本机设置 → 允许本机被控」。在宿主的仅主控窗口点「我的设备 → 刷新 → 连接 Win11-Guest」。首轮保留两端的「优先 UDP 直连」。实际选路、帧率和后续中继测试的判定方式见[双端验收记录](../../docs/windows-vm-acceptance.md)。

## 从数据光盘恢复投递

如果 `Copy-VMFile` 返回 `0x800710DF`，先查看这次回执中的 `copies`。若数组为空，客机桌面还没有启动文件。此时可使用只读数据光盘。上面的发送脚本在复制前已经保存经过核对的网卡配置和公开 CA。

在宿主有 Python 3.11+、pycdlib 1.14 的环境中构建镜像。沿用上文的工作目录、实验网段和 CA 指纹。在多次尝试的目录中选择对应的 `*.lab-config.json`。下例通过前缀查找同一次生成的配置和公有证书。

```powershell
$cfg = Get-ChildItem -LiteralPath $run.FullName -Filter '*.lab-config.json' | Sort-Object LastWriteTime -Descending | Select-Object -First 1
$ca = Join-Path $run.FullName ($cfg.Name -replace '\.lab-config\.json$','.ca.crt')
$iso = Join-Path $run.FullName ('DeskStream-' + [guid]::NewGuid() + '.iso')
$built = python scripts/lab/New-GuestLabDisc.py --config $cfg.FullName --certificate $ca --ca-sha256 $relay.ca_sha256 --output $iso | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'Failed to build the guest disc.' }
$receipt = Join-Path $run.FullName ('dvd-mount-' + [guid]::NewGuid() + '.json')
.\scripts\lab\Mount-GuestLabDisc.ps1 -VMId $vm.VMId -IsoPath $iso -Sha256 $built.sha256 -ReceiptPath $receipt
```

挂载回执为 `complete` 后，在**客机**文件资源管理器的「此电脑」中打开卷标为 **DESKSTREAM** 的 DVD，双击根目录的 **Start-GuestLab.cmd** 并确认客机 UAC。启动窗口显示复制校验、安装和验收进度。检查验收结果时使用客机的 `C:\Program Files\DeskStream-VM-Lab\evidence`。宿主的挂载回执只记录 DVD 接入状态。

## 使用 PowerShell Direct 暂存和安装

新建的空白客机也可以从已核对 SHA-256 的同一 ISO 部署 Windows 11 专业版。先关闭仍处于初始安装界面的测试客机，核对 VM 标记和 ID，再在管理员 Windows PowerShell 中执行以下命令。脚本会交叉核对 VHDX 路径、磁盘号和空白分区状态。在已有分区时会停止。部署保留微软原版首次开机设置。

```powershell
$vm = Get-VM -Name 'DeskStream-Win11-Test'
if ($vm.Generation -ne 2 -or $vm.Notes -ne 'DeskStream local Windows guest test lab (v1)' -or $vm.State -ne 'Off') { throw 'Check the lab VM identity and power state.' }
$iso = Join-Path $env:LOCALAPPDATA 'DeskStream-Lab\media\Windows11-zhCN-x64-B795B52D598B.iso'
.\scripts\lab\Install-GuestImage.ps1 -VMId $vm.VMId -IsoPath $iso
Set-VMFirmware -VM $vm -FirstBootDevice (Get-VMHardDiskDrive -VM $vm)
Start-VM -VM $vm
```

映像只向实验盘的 Windows 分区写入，BCDBoot 使用这块盘的 EFI 系统分区。进入首次设置后，在客机控制台完成系统许可、账号设置及首次登录。

在宿主机管理员终端输入来宾管理员的账户和密码。PowerShell Direct 使用 Hyper-V 通道，无需启用网络远程管理。配置完成后，脚本断开安装网络并弹出 ISO。创建干净系统检查点，用于重新执行安装和卸载。首次使用 WSL 中继时先按中继说明启动服务，再配置宿主机转发和主控端证书。

```powershell
$guest = Get-Credential -Message 'Windows guest administrator'
.\scripts\lab\windows-vm.ps1 -Action ConfigureGuest -GuestCredential $guest
.\scripts\lab\windows-vm.ps1 -Action Checkpoint -Checkpoint Clean
.\scripts\lab\Set-RelayGateway.ps1
$ca = '\\wsl.localhost\Ubuntu\home\tmiracle\.local\share\deskstream-vm-lab\tls\ca.crt'
$fingerprint = Read-Host 'DER SHA256 shown by relay.py status'
.\scripts\lab\Set-RelayEndpoint.ps1 -CertificatePath $ca -CertificateSha256 $fingerprint -Store CurrentUser
$installer = (Get-ChildItem .\dist\DeskStream-*-windows-x64.exe | Sort-Object LastWriteTime -Descending | Select-Object -First 1).FullName
$audio = Join-Path $env:LOCALAPPDATA 'DeskStream-Lab\drivers\VB-CABLE-Pack46\VBCABLE_Driver_Pack46.zip'
.\scripts\lab\windows-stage.ps1 -Installer $installer -CertificatePath $ca -CertificateSha256 $fingerprint -GuestCredential $guest -AudioDriverArchive $audio
```

`windows-stage.ps1` 校验安装包与相邻的 `.sha256`，复制到来宾的 `C:\Program Files\DeskStream-VM-Lab\stage` 并在来宾逐文件复核。它还复制公有 CA、校验指纹，用 Windows 证书库访问中继健康检查。可选的 `-AudioDriverArchive` 将已经核验的 VB-CABLE 压缩包复制到来宾。请在来宾的交互式管理员 PowerShell 运行下面的步骤。安装验收脚本先测试默认安装，再测试被控服务，最后卸载。安装周期结束后重新打开安装向导并选择被控服务，宿主机使用控制端默认选项安装。

```powershell
Set-Location 'C:\Program Files\DeskStream-VM-Lab\stage'
$installer = (Get-ChildItem .\DeskStream-*-windows-x64.exe | Select-Object -First 1).FullName
.\test-install-vm.ps1 -Installer $installer
.\test-install-vm.ps1 -Installer $installer -RunInDisposableVm
& $installer
```

如暂存目录内有多个版本，显式选择要验收的文件名并核对哈希。对于没有播放设备的来宾，按 VB-Audio 的安装说明在来宾内安装并设置默认播放设备，按要求重启来宾。在来宾的普通 PowerShell 进入同一暂存目录，运行 `.\Start-GuiMeasurement.ps1 -Role Guest` 开启首个 GUI，在这个窗口登录、绑定并允许被控。这样测量启动时配置文件尚未被后台代理占用。`desktop-probe.ps1` 和同目录的 `DesktopProbe.cs` 用于显示编号和记录输入。宿主使用仓库脚本 `Start-GuiMeasurement.ps1 -Role Viewer` 打开主控 GUI。保存已绑定设备的检查点可在宿主运行 `windows-vm.ps1 -Action Checkpoint -Checkpoint Installed`。两个检查点包含当时的设备状态，恢复后须以服务端当前授权为准。

## 2026-11-25 准备记录

| 项目 | 已核对的事实 | 后续实测 |
| --- | --- | --- |
| Windows 11 简体中文多版本 x64 | 微软原文件 `Windows11_Client_x64_zh-cn_26300_9457.iso`，9,112,440,832 字节。实际 SHA-256 `B795B52D598BF8FDEA5975844731F4A50C5713876CEFC513884354272B023AF0`，与微软公布值相同。保存在 `%LOCALAPPDATA%\DeskStream-Lab\media\Windows11-zhCN-x64-B795B52D598B.iso`。 | 开机、安装、首次登录。 |
| 物理机 | 普通 PowerShell 返回 Hyper-V 功能状态 2，管理模块缺失，未找到 `vmms`。WSL2 可用，当前路表与实验网段没有重叠。 | 待启用 Hyper-V，随后创建 VM 并运行双机验收。 |
| VB-CABLE Pack 46 | 从 VB-Audio 官网下载；ZIP SHA-256 `BC44E8974191A5A2427D6C979E2DAB08DBB09925F3F435DFA2F0BA3E45B6EB90`。x64 安装器 Authenticode 有效，Windows 10/11 x64 驱动目录签名为 Microsoft Windows Hardware Compatibility Publisher。Windows SDK SignTool 的 `verify /kp /c` 验证了 INF、SYS 属于该目录。 | 可在来宾内安装，选择 CABLE Input 为 Windows 默认播放设备，验证 WASAPI 回环、远端音频、静音和重连。 |
| Amyuni USBMMIDD v2 | 厂商 ZIP SHA-256 `629B51E9944762BAE73948171C65D09A79595CF4C771A82EBC003FBBA5B24F51`。其 INF、x64 DLL 通过微软硬件兼容性目录的 SignTool 验证。附带的安装辅助程序无 Authenticode 签名，厂商说明标记为 Windows 10 并披露广告。 | 当前 Win11 上的兼容性待测，需实际启动第二显示器并用 DeskStream 检测后才能开始防窥验收。 |
| VirtualDrivers 25.7.23 | AMD64 显示和音频发布包的 ZIP 摘要与发行页相符；两个驱动目录取得 SignPath Authenticode 签名，均未通过本机 SignTool 的内核策略验证。 | 本次实验保留 Windows 驱动信任设置，未安装这两个包。 |

驱动候选暂存在宿主的 `%LOCALAPPDATA%\DeskStream-Lab\drivers`。可选驱动须在来宾内依厂商许可与安装流程测试。Amyuni 在相近 Win11 构建已有用户报告无法生成虚拟显示器。验收时记录实际显示拓扑和 VMConnect 画面，对实体显示器的观察另行记录。[VB-Audio](https://vb-audio.com/Cable/) · [Amyuni 厂商驱动包](https://www.amyuni.com/downloads/usbmmidd_v2.zip) · [RustDesk 上游兼容性报告](https://github.com/rustdesk/rustdesk/issues/16001) · [VirtualDrivers 25.7.23](https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/tag/25.7.23)
