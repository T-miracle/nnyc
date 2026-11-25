# Windows PowerShell 5.1; launch from the guest public desktop as the signed-in user.
[CmdletBinding()]
param([switch]$ElevatedSetup)

$ErrorActionPreference = 'Stop'
$programs = [Environment]::GetFolderPath([Environment+SpecialFolder]::ProgramFiles)
$lab = Join-Path $programs 'DeskStream-VM-Lab'
$stage = Join-Path $lab 'stage'
$evidence = Join-Path $lab 'evidence'
$app = Join-Path $programs 'DeskStream'
$installer = Join-Path $stage 'DeskStream-0.1.1-windows-x64.exe'
$acceptance = Join-Path $evidence 'installer-acceptance.json'
$receipt = Join-Path $evidence 'installed.json'
$reg = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\DeskStream.Windows.x64_is1'

function Read-GuestConfig {
    $cfg = Get-Content -LiteralPath (Join-Path $stage 'lab-config.json') -Raw | ConvertFrom-Json
    if ($cfg.address -notmatch '^192\.168\.(0|[1-9][0-9]{0,2})\.2$') { throw '专用 IPv4 地址格式无效。' }
    $subnet = [int]$Matches[1]
    if ($subnet -gt 255 -or $cfg.gateway -ne "192.168.$subnet.1" -or
        $cfg.mac -notmatch '^(?:[0-9a-f]{2}[:-]?){5}[0-9a-f]{2}$' -or
        $cfg.ca_sha256 -notmatch '^[0-9a-f]{64}$' -or $cfg.installer_sha256 -notmatch '^[0-9a-f]{64}$') {
        throw '暂存的实验配置有误，请从宿主重新暂存。'
    }
    return $cfg
}

function Set-LabAddress($Config) {
    $nicMac = $Config.mac -replace '[:-]', ''
    $nics = @(Get-NetAdapter | Where-Object { ($_.MacAddress -replace '[:-]', '') -eq $nicMac })
    if ($nics.Count -ne 1 -or $nics[0].Status -ne 'Up') { throw '未找到已连接的专用测试网卡，请核对虚拟交换机和 MAC 地址。' }
    $index = $nics[0].InterfaceIndex
    $all = @(Get-NetIPAddress -AddressFamily IPv4)
    $wanted = @($all | Where-Object IPAddress -eq $Config.address)
    if ($wanted | Where-Object { $_.InterfaceIndex -ne $index -or $_.PrefixLength -ne 24 }) {
        throw '专用 IPv4 地址与现有配置冲突，请检查客机网络。'
    }
    if ($all | Where-Object { $_.InterfaceIndex -eq $index -and $_.IPAddress -ne $Config.address -and $_.IPAddress -notlike '169.254.*' }) {
        throw '该网卡已有其他 IPv4 配置，请检查专用网卡。'
    }
    if (!$wanted) {
        New-NetIPAddress -InterfaceIndex $index -IPAddress $Config.address -PrefixLength 24 -AddressFamily IPv4 | Out-Null
    }
    for ($i = 0; $i -lt 25; $i++) {
        $ip = Get-NetIPAddress -InterfaceIndex $index -IPAddress $Config.address
        if ($ip.AddressState -eq 'Preferred') { return }
        if ($ip.AddressState -eq 'Duplicate') { throw '测试网段存在重复的客机 IP 地址。' }
        Start-Sleep -Milliseconds 250
    }
    throw '专用 IPv4 地址尚未就绪，请稍后重试。'
}

# Writes in the administrator-owned directory; readers see either the old or the complete new receipt.
function Save-Record([string]$Path, $Record) {
    $temp = $Path + '.' + [guid]::NewGuid().ToString('N')
    try {
        [IO.File]::WriteAllText($temp, ($Record | ConvertTo-Json -Depth 5), [Text.UTF8Encoding]::new($false))
        if ([IO.File]::Exists($Path)) { [IO.File]::Replace($temp, $Path, [System.Management.Automation.Language.NullString]::Value) }
        else { [IO.File]::Move($temp, $Path) }
    } finally { if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) } }
}

# Exact release and SCM registration required before resuming a successful installation.
function Test-LabInstall {
    $version = (Get-ItemProperty -LiteralPath $reg -ErrorAction SilentlyContinue).DisplayVersion
    if ($version -ne '0.1.1') { return $false }
    foreach ($name in @('desk-client.exe','desk-media.exe','desk-service.exe','unins000.exe')) {
        if (!(Test-Path -LiteralPath (Join-Path $app $name) -PathType Leaf)) { return $false }
    }
    $service = Get-CimInstance Win32_Service -Filter "Name='DeskStreamHost'"
    if (!$service -or $service.PathName -ne ('"' + (Join-Path $app 'desk-service.exe') + '"') -or
        $service.StartMode -ne 'Auto' -or $service.StartName -notin @('LocalSystem', 'NT AUTHORITY\SYSTEM')) { return $false }
    if ($service.State -ne 'Running') {
        Start-Service -Name DeskStreamHost
        (Get-Service -Name DeskStreamHost).WaitForStatus('Running', [TimeSpan]::FromSeconds(15))
    }
    return $true
}

function Install-GuestProduct($Config) {
    $sha = $Config.installer_sha256
    if ((Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash -ne $sha -or
        ((Get-Content -LiteralPath ($installer + '.sha256') -Raw).Trim() -split '\s+')[0] -ne $sha) {
        throw '安装包 SHA-256 校验失败，请重新暂存。'
    }
    $testScript = Join-Path $stage 'test-install-vm.ps1'
    $startRecord = Join-Path $evidence 'install-started.json'
    if (!(Test-Path -LiteralPath $acceptance)) {
        Write-Host '正在验收默认安装、被控服务安装及两次卸载。'
        $preflight = (& $testScript -Installer $installer) | ConvertFrom-Json
        if (!$preflight.canRunDisposableVmTest) {
            throw '首次安装验收需要干净的客机。已有安装、遗留文件或非交互会话会阻止这一步。'
        }
        $runLog = Join-Path $evidence ('acceptance-' + [guid]::NewGuid().ToString('N') + '.txt')
        $output = @(& $testScript -Installer $installer -RunInDisposableVm | Tee-Object -FilePath $runLog)
        $summary = $output[-1] | ConvertFrom-Json
        if ($summary.result -ne 'passed' -or $summary.sha256 -ne $sha) {
            throw "安装验收缺少通过记录，详见 $runLog"
        }
        Save-Record $acceptance $summary
    }
    $verified = Get-Content -LiteralPath $acceptance -Raw | ConvertFrom-Json
    if ($verified.result -ne 'passed' -or $verified.sha256 -ne $sha) { throw '现有验收凭据与本次安装包不匹配。' }
    $started = Test-Path -LiteralPath $startRecord
    if ($started) {
        $owned = Get-Content -LiteralPath $startRecord -Raw | ConvertFrom-Json
        if ($owned.sha256 -ne $sha) { throw '以前的安装记录与当前版本不匹配。' }
    }
    if (!$started -or !(Test-LabInstall)) {
        $preflight = (& $testScript -Installer $installer) | ConvertFrom-Json
        if (!$preflight.canRunDisposableVmTest) {
            throw '检测到已有安装或未完成的安装。已保留现状和验收记录，请检查后再继续。'
        }
        Save-Record $startRecord @{sha256=$sha; time=[DateTime]::UtcNow.ToString('o')}
        $installLog = Join-Path $evidence ('install-' + [guid]::NewGuid().ToString('N') + '.log')
        Write-Host '正在正式安装 DeskStream 被控服务。'
        $argsList = @('/VERYSILENT','/SUPPRESSMSGBOXES','/SP-','/NORESTART','/TASKS=host',('/LOG="' + $installLog + '"'))
        $process = Start-Process -FilePath $installer -ArgumentList $argsList -Wait -PassThru
        if ($process.ExitCode -ne 0) { throw "安装程序返回 $($process.ExitCode)，详见 $installLog" }
        if (!(Test-LabInstall)) { throw '正式安装未通过服务或程序检查，请查看安装日志。' }
    }
    Save-Record $receipt @{sha256=$sha; result='passed'; service='DeskStreamHost'; time=[DateTime]::UtcNow.ToString('o')}
}

try {
    if (![Environment]::Is64BitProcess -or $PSScriptRoot -ne $stage -or [Diagnostics.Process]::GetCurrentProcess().SessionId -eq 0) {
        throw '请从 Win11 测试客机桌面双击 Start-GuestLab.cmd。'
    }
    $model = Get-CimInstance Win32_ComputerSystem
    if ($model.Model -ne 'Virtual Machine' -or $model.Manufacturer -ne 'Microsoft Corporation') {
        throw '此启动器只能在 Hyper-V 测试客机内运行。'
    }
    $administrator = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    $config = Read-GuestConfig
    $lastErrorPath = Join-Path $evidence 'setup-error.txt'
    if ($ElevatedSetup) {
        if (!$administrator) { throw '客机安装步骤需要客机管理员权限。' }
        $null = New-Item -ItemType Directory -Path $evidence -Force
        $lockPath = Join-Path $evidence 'setup.lock'
        $handle = [IO.File]::Open($lockPath, 'OpenOrCreate', 'ReadWrite', 'None')
        try {
            [IO.File]::WriteAllText($lastErrorPath,'')
            Set-LabAddress $config
            & (Join-Path $stage 'Set-RelayEndpoint.ps1') -CertificatePath (Join-Path $stage 'ca.crt') -CertificateSha256 $config.ca_sha256 -Gateway $config.gateway -Store LocalMachine
            Install-GuestProduct $config
        } catch {
            [IO.File]::WriteAllText($lastErrorPath, $_.Exception.Message, [Text.UTF8Encoding]::new($true))
            throw
        } finally { $handle.Dispose() }
        exit 0
    }
    if ($administrator) { throw '请关闭管理员窗口，回到客机普通桌面双击 Start-GuestLab.cmd。' }
    Write-Host '将在客机内配置专用网卡、验证中继、验收安装并启动被控端。请确认客机的 Windows 管理员提示。'
    $arguments = '-NoProfile -ExecutionPolicy Bypass -File "' + $PSCommandPath + '" -ElevatedSetup'
    $setup = Start-Process -FilePath (Join-Path $PSHOME 'powershell.exe') -Verb RunAs -ArgumentList $arguments -Wait -PassThru
    if ($setup.ExitCode -ne 0) {
        if (Test-Path -LiteralPath $lastErrorPath) { Write-Host (Get-Content -LiteralPath $lastErrorPath -Raw) }
        throw "客机准备未完成（退出码 $($setup.ExitCode)）。日志目录为 $evidence"
    }
    Write-Host '在 DeskStream 登录页输入服务器 https://deskstream.test:18443 和账号 vm-lab。'
    Write-Host '登录后允许本机被控，再从宿主的设备列表连接这台客机。'
    Write-Host "安装验收记录位于 $acceptance"
    $session = (Get-Process -Id $PID).SessionId
    $running = @(Get-Process -Name desk-client -ErrorAction SilentlyContinue | Where-Object {
        $_.SessionId -eq $session -and $_.Path -eq (Join-Path $app 'desk-client.exe') -and $_.MainWindowHandle -ne 0
    })
    if ($running) {
        Write-Host '已打开的 DeskStream 窗口将继续使用当前会话。'
        Start-Process -FilePath (Join-Path $app 'desk-client.exe')
    } else {
        & (Join-Path $stage 'Start-GuiMeasurement.ps1') -Role Guest
    }
} catch {
    Write-Host $_.Exception.Message -ForegroundColor Red
    exit 1
}
