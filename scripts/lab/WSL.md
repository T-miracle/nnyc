# WSL2 Ubuntu 中继实验

Windows 主控和 Windows 11 客户机共用 `https://deskstream.test:18443` 和 `turn:deskstream.test:13478?transport=tcp`。宿主机在内部 Hyper-V 交换机的专用地址转发这两个 TCP 端口。Ubuntu 中的 Caddy 终结 TLS，转发 HTTP 与 WebSocket 给 Linux 版 desk-signal。会话获批后，两端分别获得短期 TURN 凭据。两端都选择中继时，coturn 的两个分配在 Ubuntu 内通过 UDP 交换媒体。局域网直连使用两台 Windows 设备的 ICE 主机候选地址。

## 启动 Ubuntu 服务

在仓库根目录的普通 Windows PowerShell 中运行。脚本使用 WSL2 NAT、Ubuntu 24.04 x86-64、Python 3、OpenSSL、curl、Ubuntu APT 软件源，以及 `dist` 下带 SHA-256 校验文件的 Linux 发布包。可以通过 `-Archive` 传入 Ubuntu 可见的归档路径。

```powershell
.\scripts\lab\Invoke-Relay.ps1 Start
$relay = .\scripts\lab\Invoke-Relay.ps1 Status | ConvertFrom-Json
$private = '\\wsl.localhost\Ubuntu' + ($relay.state -replace '/', '\')
$ca = Join-Path $private 'tls\ca.crt'
```

第一次启动会为当前 Ubuntu 用户创建 `~/.local/share/deskstream-vm-lab`，目录权限为 0700，私密文件为 0600。脚本优先使用已有 Caddy 和 coturn，也可以下载 Ubuntu 软件包到专用目录直接解包。服务各自的日志、SQLite 和配置均位于该目录。证书仅签发给实验域名，本次签发后销毁 CA 私钥。再次启动会保留既有证书和设备绑定。

实验账号为 `vm-lab`，随机密码保存在 `account.password`。在设备登录对话框使用这个账号。复制到客户机的文件只有公开的 `tls/ca.crt` 和实验脚本。

## 将客户机接入私有交换机

先用虚拟机脚本建好 `DeskStream-Lab` 内部交换机和专用网卡。默认宿主机地址为 `192.168.247.1`，客户机为 `192.168.247.2`。在宿主机管理员 PowerShell 中运行，下述变量来自上面的状态查询。

```powershell
.\scripts\lab\Set-RelayGateway.ps1
.\scripts\lab\Set-RelayEndpoint.ps1 -CertificatePath $ca -CertificateSha256 $relay.ca_sha256
```

在客户机管理员 PowerShell 中，用复制进去的公开 CA 和相同的 DER SHA-256 配置系统信任。虚拟机的 staging 脚本也可以代为执行此步。

```powershell
.\Set-RelayEndpoint.ps1 -CertificatePath .\ca.crt -CertificateSha256 $CaHash -Store LocalMachine
```

两端的配置脚本都检查真实 HTTPS 健康响应。宿主机只信任到当前用户，客户机信任到 LocalMachine 以供其 Windows 服务使用。若机器通过代理访问互联网，为启动实验应用的进程将 `deskstream.test` 加入 `NO_PROXY`。如果 WSL 地址随重启改变，重新启动中继并在宿主机执行 `Set-RelayGateway.ps1`，它会更新两条自有转发。

## 验证信令、媒体及数据通道

在 Windows 安装 Python 测试依赖。可以使用专用虚拟环境。默认程序为 `target/release/desk-media.exe`，也可通过 `--media` 选择已安装的可执行文件。

```powershell
python -m venv .tools\relay-check
$py = '.\.tools\relay-check\Scripts\python.exe'
& $py -m pip install 'websockets==15.0.1'
& $py scripts/lab/verify_relay.py --ca $ca --password-file "$private\account.password" --report target/acceptance/wsl-lab-native.json
```

在 Hyper-V 私有网关配置前，同一条命令可加 `--connect-address $relay.wsl` 让 Windows 直接连接 Ubuntu NAT 地址。该选项保留 TLS 服务名和证书校验。脚本注册两个临时设备、通过 WSS 批准会话，将两份短期凭据分别交给两个原生媒体进程。每一条 offer、answer 和 trickle ICE candidate 都经过 Linux 信令服务。测试读取两端实际选中的 candidate pair，并检查 H.264 解码、Opus、静音恢复及双向 DataChannel。结束时撤销本次测试设备。

2026-11-25 的 Windows→WSL NAT 记录中，Linux 服务转发了 1 条 offer、1 条 answer 和双方各 2 条 ICE candidate。双方均选中 relay。硬解码端接收 1280×720 画面、68 帧和 299 个音频块，3.016 秒测量窗内平均 22.21 fps，接收端统计为 1,443 个接收包和 150 个丢包。输入为 Windows 测试图案和测试音。客户机路由、真实桌面、物理显示、稳定帧率分别需要对应的验收。 [原始统计](../../docs/results/wsl-lab-native.json)

0.1.1 安装包 SHA-256 为 `63f973662a080436256cd3340da9ce94823f19273e234861f2c2efac8f985d89`。从中解出的两份媒体进程使用包内 GStreamer、Windows 系统 DLL 和新的插件缓存，在独立验收中经 Linux WSS 协商、经 coturn 中继，接收端得到 72 帧、357 个音频块，3.016 秒内平均 23.54 fps。指定 `--media` 为已安装的 `desk-media.exe` 即可复现此路径。 [安装包媒体记录](../../docs/results/wsl-lab-packaged.json)

同一脚本加 `--path direct` 将两个进程限定到本地 ICE 地址。Windows 同机回环中，双方各通过 WSS 转发 28 条 ICE candidate，所选路径均为 LAN，接收端平均 29.85 fps。 [直连记录](../../docs/results/wsl-lab-direct.json)

另一轮测试通过同一 WSL coturn 运行两份 Windows 应用和测试信令服务，覆盖隔离输入、双向剪贴板、双向文件哈希、取消、掉线重连和撤销。自动重连为 7.06 秒，20 次从控制命令到隔离输入处理器的采样 P95 为 12.87 毫秒。 [应用会话记录](../../docs/results/wsl-lab-session.json)

## 停止与撤除

`Invoke-Relay.ps1 Stop` 停止这个实例的三个服务并保留实验资料。完全撤除网络配置时，先在客户机运行原来的 `Set-RelayEndpoint.ps1` 命令并追加 `-Remove`，再在宿主机执行下面的命令。撤除信任需保留该实例的公开 CA 以核对指纹。

```powershell
.\scripts\lab\Set-RelayEndpoint.ps1 -CertificatePath $ca -CertificateSha256 $relay.ca_sha256 -Remove
.\scripts\lab\Set-RelayGateway.ps1 -Remove
.\scripts\lab\Invoke-Relay.ps1 Stop
```

需要留存绑定时可将数据库备份到新文件。在 Ubuntu 中执行以下命令。

```bash
lab="$HOME/.local/share/deskstream-vm-lab"
"$lab/desk-signal" --db "$lab/signal.sqlite3" backup "$lab/backup-$(date +%s).sqlite3"
```
