# Windows PowerShell 5.1. The DVD root is read-only; the original user opens the measured GUI.
[CmdletBinding()]
param([switch]$ElevatedSetup)

$ErrorActionPreference = 'Stop'
$lab = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DeskStream-VM-Lab'
$stage = Join-Path $lab 'stage'
$evidence = Join-Path $lab 'evidence'
$payload = Join-Path $PSScriptRoot 'payload'
$failure = Join-Path $evidence 'dvd-error.txt'
$release = 'DeskStream-0.1.1-windows-x64.exe'

function Get-DiscFiles {
    $required = @($release, ($release + '.sha256'), 'ca.crt', 'lab-config.json', 'test-install-vm.ps1',
        'Set-RelayEndpoint.ps1', 'Start-GuiMeasurement.ps1', 'desktop-probe.ps1', 'DesktopProbe.cs',
        'Start-GuestLab.cmd', 'Initialize-GuestLab.ps1')
    $allowed = $required + @('VBCABLE_Driver_Pack46.zip')
    $files = @{}
    foreach ($entry in (Get-Content -LiteralPath (Join-Path $payload 'manifest.json') -Raw | ConvertFrom-Json)) {
        if ($entry.name -notin $allowed -or $files.ContainsKey($entry.name) -or $entry.sha256 -notmatch '^[a-f0-9]{64}$') {
            throw 'Invalid or repeated file in the DVD manifest.'
        }
        $files[$entry.name] = $entry.sha256
    }
    foreach ($name in $required) {
        if (!$files.ContainsKey($name)) { throw "Missing DVD manifest entry: $name" }
    }
    return $files
}

function Copy-VerifiedFile([string]$Source,[string]$Destination,[string]$Hash) {
    # Verify the exact bytes that will be published. A partial copy never replaces the destination.
    $temp = "$Destination.$([guid]::NewGuid().ToString('N')).tmp"
    try {
        [IO.File]::Copy($Source, $temp)
        [IO.File]::SetAttributes($temp, [IO.FileAttributes]::Normal)
        if ((Get-FileHash -LiteralPath $temp -Algorithm SHA256).Hash -ne $Hash) { throw "DVD hash mismatch: $Source" }
        if ([IO.File]::Exists($Destination)) {
            [IO.File]::Replace($temp, $Destination, [Management.Automation.Language.NullString]::Value)
        } else {
            [IO.File]::Move($temp, $Destination)
        }
    } finally {
        if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) }
    }
}

try {
    if (![Environment]::Is64BitProcess -or [Diagnostics.Process]::GetCurrentProcess().SessionId -eq 0) {
        throw '请在客机桌面打开 DVD 驱动器，双击 Start-GuestLab.cmd。'
    }
    $drive = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($PSScriptRoot))
    if ($drive.DriveType -ne 'CDRom') { throw '请从挂载的只读实验 DVD 运行此启动器。' }
    $system = Get-CimInstance Win32_ComputerSystem
    if ($system.Manufacturer -ne 'Microsoft Corporation' -or $system.Model -ne 'Virtual Machine') {
        throw '该光盘用于 Hyper-V 的 Windows 测试客机。'
    }
    $files = Get-DiscFiles
    $cfgPath = Join-Path $payload 'lab-config.json'
    if ((Get-FileHash -LiteralPath $cfgPath).Hash -ne $files['lab-config.json']) { throw 'DVD 网络配置校验失败。' }
    $cfg = Get-Content -LiteralPath $cfgPath -Raw | ConvertFrom-Json
    $mac = $cfg.mac -replace '[:-]', ''
    $adapters = @(Get-NetAdapter | Where-Object { ($_.MacAddress -replace '[:-]', '') -eq $mac })
    if ($mac -notmatch '^[a-f0-9]{12}$' -or $mac -eq '000000000000' -or $adapters.Count -ne 1) {
        throw '客机的网卡与实验光盘不匹配。请核对虚拟机。'
    }
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if ($ElevatedSetup) {
        if (!$admin) { throw '复制和安装需要客机管理员权限。' }
        $null = New-Item -ItemType Directory -Path $stage, $evidence -Force
        $lock = [IO.File]::Open((Join-Path $evidence 'dvd.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
        try {
            [IO.File]::WriteAllText($failure, '')
            Write-Host '正在从 DVD 复制并校验安装文件。'
            foreach ($name in $files.Keys) {
                Copy-VerifiedFile (Join-Path $payload $name) (Join-Path $stage $name) $files[$name]
            }
            $desktop = [Environment]::GetFolderPath('CommonDesktopDirectory')
            Copy-VerifiedFile (Join-Path $stage 'Start-GuestLab.cmd') (Join-Path $desktop 'Start-GuestLab.cmd') $files['Start-GuestLab.cmd']
            Write-Host '安装文件已就绪，正在配置客机并运行安装验收。'
            & (Join-Path $stage 'Initialize-GuestLab.ps1') -ElevatedSetup
            if ($LASTEXITCODE -ne 0) {
                $detail = Join-Path $evidence 'setup-error.txt'
                if (Test-Path -LiteralPath $detail) { throw (Get-Content -LiteralPath $detail -Raw) }
                throw "安装验收返回 $LASTEXITCODE。日志位于 $evidence"
            }
        } catch {
            [IO.File]::WriteAllText($failure, $_.Exception.Message, [Text.UTF8Encoding]::new($true))
            throw
        } finally { $lock.Dispose() }
        exit 0
    }
    if ($admin) { throw '请在客机的普通桌面上双击光盘中的 Start-GuestLab.cmd。' }
    Write-Host '请在客机内确认管理员提示。安装验收可能需要几分钟。'
    $argsList = '-NoLogo -NoProfile -ExecutionPolicy Bypass -File "' + $PSCommandPath + '" -ElevatedSetup'
    $child = Start-Process (Join-Path $PSHOME 'powershell.exe') -Verb RunAs -ArgumentList $argsList -PassThru -Wait
    if ($child.ExitCode -ne 0) {
        if (Test-Path -LiteralPath $failure) { Write-Host (Get-Content -LiteralPath $failure -Raw) }
        throw "客机准备失败（退出码 $($child.ExitCode)）。请保留此窗口。"
    }
    Write-Host '在 DeskStream 登录 https://deskstream.test:18443，用户名 vm-lab，登录后点「允许本机被控」。'
    $sessionId = [Diagnostics.Process]::GetCurrentProcess().SessionId
    $client = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DeskStream\desk-client.exe'
    $open = @(Get-CimInstance Win32_Process -Filter "Name='desk-client.exe' AND SessionId=$sessionId" | Where-Object {
        $_.ExecutablePath -eq $client -and $_.CommandLine -match '(?:^|\s)--session-report\s' -and
        $_.CommandLine -notmatch '(?:^|\s)--(?:viewer-only|profile|background-host|console|lab)(?:=|\s|$)'
    })
    if ($open) { Start-Process -FilePath $client }
    else { & (Join-Path $stage 'Start-GuiMeasurement.ps1') -Role Guest }
} catch {
    Write-Host $_.Exception.Message -ForegroundColor Red
    exit 1
}
