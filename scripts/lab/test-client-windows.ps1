param(
    [Parameter(Mandatory)][Diagnostics.Process]$HostProcess,
    [Parameter(Mandatory)][Diagnostics.Process]$Viewer,
    [Parameter(Mandatory)][string]$RunDir,
    [switch]$CheckFilePicker, [switch]$CheckVisibleVideo, [string]$Python='python', [string]$PreviewDir
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
if (!('DeskStreamLab.WindowCommands' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
namespace DeskStreamLab {
    public static class WindowCommands {
        [DllImport("user32.dll", EntryPoint = "PostMessageW", SetLastError = true)]
        public static extern bool PostMessage(IntPtr hwnd, uint message, UIntPtr wParam, IntPtr lParam);
        [DllImport("user32.dll")]
        public static extern uint GetDpiForWindow(IntPtr hwnd);
        [DllImport("user32.dll")]
        public static extern bool SetWindowPos(IntPtr hwnd, IntPtr insertAfter, int x, int y, int w, int h, uint flags);
        [DllImport("user32.dll")]
        public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    }
}
'@
}

$homeTitle = 'DeskStream · 远程桌面'
$remoteTitle = 'DeskStream · host · 远程会话'
$pictureCheck = Join-Path $PSScriptRoot 'check-test-picture.py'
$connectClicks = [System.Collections.Generic.List[long]]::new()
$capturedScreenshots = [System.Collections.Generic.List[string]]::new()
if ($PreviewDir) { [void](New-Item -ItemType Directory -Path $PreviewDir -Force) }
if ($PreviewDir -or $CheckVisibleVideo) {
    $captureTool = & (Join-Path $PSScriptRoot 'build-window-capture.ps1') -Output (Join-Path (Split-Path -Parent $RunDir) 'lab-window-capture')
}

function Wait-Window($process, [string]$title, [switch]$Absent) {
    $condition = [System.Windows.Automation.AndCondition]::new(
        [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::ProcessIdProperty, $process.Id),
        [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::NameProperty, $title))
    $timeout = [DateTime]::UtcNow.AddSeconds(25)
    do {
        if ($process.HasExited) { throw "Test client exited while waiting for $title." }
        $element = [System.Windows.Automation.AutomationElement]::RootElement.FindFirst([System.Windows.Automation.TreeScope]::Children, $condition)
        if ($Absent) {
            if (!$element) { return }
        } elseif ($element -and $element.Current.NativeWindowHandle) {
            return [IntPtr]$element.Current.NativeWindowHandle
        }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $timeout)
    throw "Window state not reached: $title (absent=$Absent)."
}
function Find-Button([IntPtr]$handle, [string]$name) {
    $tree = [System.Windows.Automation.AutomationElement]::FromHandle($handle)
    $condition = [System.Windows.Automation.PropertyCondition]::new([System.Windows.Automation.AutomationElement]::NameProperty, $name)
    foreach ($element in $tree.FindAll([System.Windows.Automation.TreeScope]::Descendants, $condition)) {
        $pattern = $null
        if ($element.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$pattern) -or
            $element.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$pattern) -or
            $element.TryGetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern, [ref]$pattern)) { return $element }
    }
}
function Button([IntPtr]$handle, [string]$name, [switch]$WaitOnly, [switch]$Absent) {
    $timeout = [DateTime]::UtcNow.AddSeconds(25)
    do {
        try {
            $item = Find-Button $handle $name
            if ($Absent) {
                if (!$item) { return }
            } elseif ($item -and $item.Current.IsEnabled) {
                if (!$WaitOnly) {
                    $invoke = $null
                    Write-Host "Invoking $name"
                    if ($item.TryGetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern, [ref]$invoke)) {
                        if ($name -eq '连接 host') { $connectClicks.Add([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()) }
                        $invoke.Invoke()
                    } elseif ($item.TryGetCurrentPattern([System.Windows.Automation.TogglePattern]::Pattern, [ref]$invoke)) {
                        $invoke.Toggle()
                    } else {
                        $item.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
                    }
                }
                return
            }
        } catch [System.Windows.Automation.ElementNotAvailableException] {
            # Refreshing the device list or rebuilding a menu can replace the old element.
        }
        Start-Sleep -Milliseconds 120
    } while ([DateTime]::UtcNow -lt $timeout)
    $tree = [System.Windows.Automation.AutomationElement]::FromHandle($handle)
    $labels = $tree.FindAll([System.Windows.Automation.TreeScope]::Descendants,
        [System.Windows.Automation.Condition]::TrueCondition) | ForEach-Object { $_.Current.Name } | Where-Object { $_ }
    throw "Button state not reached: $name (absent=$Absent). Visible labels: $($labels -join ' | ')."
}
function Snapshot([IntPtr]$handle, [string]$filename) {
    if (!$PreviewDir) { return }
    & $Python $pictureCheck $handle.ToInt64() (Join-Path $PreviewDir $filename) --capture-tool $captureTool --snapshot
    if ($LASTEXITCODE -ne 0) { throw "Could not save $filename." }
    $capturedScreenshots.Add($filename)
}
function Check-ConnectionOverlay([IntPtr]$handle, [string]$state) {
    & $Python $pictureCheck $handle.ToInt64() --capture-tool $captureTool --overlay $state
    if ($LASTEXITCODE -ne 0) { throw "Connection overlay did not reach state $state." }
}
function Open-Quality([IntPtr]$handle) {
    if (Find-Button $handle '30 fps') { return }
    if (!(Find-Button $handle '画质')) {
        Button $handle '控制中心'
        Button $handle '画质' -WaitOnly
        if ($PreviewDir -and !(Test-Path -LiteralPath (Join-Path $PreviewDir 'control-center.png'))) {
            Snapshot $handle 'control-center.png'
        }
    }
    Button $handle '画质'
    Button $handle '30 fps' -WaitOnly
}

function Wait-BitrateSlider([IntPtr]$handle, [int]$expected) {
    $condition = [System.Windows.Automation.PropertyCondition]::new(
        [System.Windows.Automation.AutomationElement]::NameProperty, '码率（Mbps）')
    $until = [DateTime]::UtcNow.AddSeconds(10)
    do {
        try {
            $tree = [System.Windows.Automation.AutomationElement]::FromHandle($handle)
            $slider = $tree.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $condition)
            if ($slider) {
                $range = $slider.GetCurrentPattern([System.Windows.Automation.RangeValuePattern]::Pattern).Current
                if ($range.Minimum -eq 1 -and $range.Maximum -eq 500 -and $range.Value -eq $expected) { return }
            }
        } catch [System.Windows.Automation.ElementNotAvailableException] {}
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $until)
    throw "The bitrate slider did not expose $expected Mbps in the 1–500 Mbps range."
}

$hostHome = Wait-Window $HostProcess $homeTitle
$viewerHome = Wait-Window $Viewer $homeTitle
Button $hostHome '本机设置'
Button $hostHome '检测防窥驱动'
Button $viewerHome '全部设备'
Button $viewerHome '仅看在线'
Button $viewerHome '查看设备'
Button $viewerHome '连接 host' -WaitOnly
Snapshot $viewerHome 'home.png'
if ($PreviewDir) {
    $previousDpi = [DeskStreamLab.WindowCommands]::SetThreadDpiAwarenessContext([IntPtr](-4))
    $tree = [System.Windows.Automation.AutomationElement]::FromHandle($viewerHome)
    $bounds = $tree.Current.BoundingRectangle
    $scale = [DeskStreamLab.WindowCommands]::GetDpiForWindow($viewerHome) / 96.0
    try {
        # NOMOVE | NOZORDER | NOACTIVATE: only resize the isolated viewer.
        if (![DeskStreamLab.WindowCommands]::SetWindowPos($viewerHome, [IntPtr]::Zero, 0, 0, [int](640 * $scale), [int](420 * $scale), 0x16)) { throw 'Could not resize the test window.' }
        Start-Sleep -Milliseconds 400
        $actual = $tree.Current.BoundingRectangle
        foreach ($name in '连接 host','向 host 传输文件','全部设备','本机设置') {
            $rect = (Find-Button $viewerHome $name).Current.BoundingRectangle
            if (!$rect -or $rect.IsEmpty -or !$actual.Contains($rect.X + $rect.Width / 2, $rect.Y + $rect.Height / 2)) {
                throw "Control outside of the minimum-size home window: $name"
            }
        }
        Snapshot $viewerHome 'home-minimum.png'
    } finally {
        [void][DeskStreamLab.WindowCommands]::SetWindowPos($viewerHome, [IntPtr]::Zero, 0, 0, [int]$bounds.Width, [int]$bounds.Height, 0x16)
        [void][DeskStreamLab.WindowCommands]::SetThreadDpiAwarenessContext($previousDpi)
    }
}
Write-Host 'Verified device navigation and the home window.'
Button $viewerHome '连接 host'
$remote = Wait-Window $Viewer $remoteTitle
if ($remote -eq $viewerHome -or (Wait-Window $Viewer $homeTitle) -ne $viewerHome) { throw 'The remote session replaced the original home window.' }
Button $remote '显示屏 1' -WaitOnly
Button $remote '显示屏 2' -WaitOnly
if ($CheckVisibleVideo) {
    & $Python $pictureCheck $remote.ToInt64() (Join-Path $RunDir 'viewer.gray') --capture-tool $captureTool
    if ($LASTEXITCODE -ne 0) { throw 'No advancing lab video in the remote window.' }
}
Snapshot $remote 'session.png'
if ($CheckVisibleVideo) {
    Check-ConnectionOverlay $remote 'shown'
    Snapshot $remote 'connection-overlay.png'
    Button $remote '控制中心'
    Button $remote '全屏'
    Check-ConnectionOverlay $remote 'shown'
    Button $remote '控制中心'
    Button $remote '退出全屏'
    Button $remote '控制中心'
    Snapshot $remote 'connection-overlay-control.png'
    Button $remote '显示连接信息'
    Button $remote '控制中心'
    Check-ConnectionOverlay $remote 'hidden'
    Snapshot $remote 'connection-overlay-hidden.png'
}
Write-Host 'Verified a second window for the session and both monitor tabs.'

# The two isolated monitors advertise different maximum refresh rates. The second
# screen's 60 Hz ceiling is sent back by the host, so a tab highlight alone cannot pass.
Open-Quality $remote
Button $remote '120 fps' -WaitOnly
$rootRow = (Find-Button $remote '画质').Current.BoundingRectangle
$detailRow = (Find-Button $remote '120 fps').Current.BoundingRectangle
if ($detailRow.Right -ge $rootRow.Left) { throw 'The quality submenu must fly out to the left of the main menu.' }
foreach ($name in '30 Mbps','14 Mbps','8 Mbps','自定义码率') { Button $remote $name -WaitOnly }
Button $remote '自动码率' -Absent
Snapshot $remote 'quality.png'
if ($CheckVisibleVideo) {
    $row = (Find-Button $remote '30 fps').Current.BoundingRectangle
    $x = [int]($row.X + $row.Width / 2)
    $y = [int]($row.Y + $row.Height / 2)
    & $Python $pictureCheck $remote.ToInt64() --hit $x $y
    if ($LASTEXITCODE -ne 0) { throw 'The native video surface intercepted the submenu.' }
}
Button $remote '控制中心'
Button $remote '30 fps' -Absent
Button $remote '退出远控' -Absent
if ($CheckVisibleVideo) {
    & $Python $pictureCheck $remote.ToInt64() --focus
    if ($LASTEXITCODE -ne 0) { throw 'Keyboard focus did not return to the native video surface.' }
}
Button $remote '显示屏 2'
Open-Quality $remote
Button $remote '60 fps' -WaitOnly
Button $remote '120 fps' -Absent
Button $remote '控制中心'
Button $remote '30 fps' -Absent
if ($CheckVisibleVideo) {
    & $Python $pictureCheck $remote.ToInt64() (Join-Path $RunDir 'viewer-display2.gray') --capture-tool $captureTool
    if ($LASTEXITCODE -ne 0) { throw 'Video on the selected second display did not resume.' }
}
Button $remote '控制中心'
Button $remote '切换下一个屏幕'
Button $remote '退出远控' -Absent
Open-Quality $remote
Button $remote '120 fps' -WaitOnly
Button $remote '4K'
Open-Quality $remote
Button $remote '30 fps'
Open-Quality $remote
Button $remote '30 Mbps'
Open-Quality $remote
Button $remote '自定义码率'
Wait-BitrateSlider $remote 30
Button $remote '提高 1 Mbps'
Wait-BitrateSlider $remote 31
Snapshot $remote 'custom-bitrate.png'
Button $remote '应用码率'
Open-Quality $remote
Button $remote '自定义码率'
Wait-BitrateSlider $remote 31
Button $remote '返回上一级'
Write-Host 'Verified host-confirmed monitor limits, the next-screen command, and quality settings.'

if (Find-Button $remote '30 fps') {
    Button $remote '控制中心'
    Button $remote '30 fps' -Absent
}
if (!(Find-Button $remote '工具')) { Button $remote '控制中心' }
Button $remote '工具'
Button $remote '虚拟键盘'
Button $remote '关闭虚拟键盘'
Button $remote '关闭虚拟键盘' -Absent
Button $remote '控制中心'
Button $remote '工具'
Button $remote '连接详情'
Button $remote '关闭菜单'
Button $remote '关闭菜单' -Absent
Button $remote '控制中心'
Button $remote '退出远控' -WaitOnly
Snapshot $remote 'control-center.png'
$endLockOff = '退出远控时锁定被控电脑，已关闭'
$endLockOn = '退出远控时锁定被控电脑，已开启'
Button $remote '安全'
Button $remote $endLockOff
Button $remote $endLockOn -WaitOnly
Snapshot $remote 'security-lock-on.png'
Button $remote '退出远控'
Wait-Window $Viewer $remoteTitle -Absent
if ((Wait-Window $Viewer $homeTitle) -ne $viewerHome) { throw 'Ending the session recreated the home window.' }
Write-Host 'Verified keyboard and connection menus and returned to the original home window.'

Button $viewerHome '向 host 传输文件'
$remote = Wait-Window $Viewer $remoteTitle
Button $remote '发送文件' -WaitOnly
if ($CheckVisibleVideo) { Check-ConnectionOverlay $remote 'hidden' }
if ($CheckFilePicker) {
    $batch = New-Item -ItemType Directory -Path (Join-Path $RunDir 'batch')
    $names = @('桌面参考图.bin','操作记录.bin')
    foreach ($name in $names) {
        $bytes = [byte[]]::new(2097152)
        [Security.Cryptography.RandomNumberGenerator]::Fill($bytes)
        [IO.File]::WriteAllBytes((Join-Path $batch.FullName $name), $bytes)
    }
    $helper = New-AppProcess (Get-Command $Python).Source (@((Join-Path $PSScriptRoot 'select-test-files.py'),[string]$Viewer.Id,$batch.FullName) + $names)
    try {
        Button $remote '发送文件'
        if (!$helper.WaitForExit(30000) -or $helper.ExitCode -ne 0) { throw 'Windows file picker test failed.' }
    } finally {
        if (!$helper.HasExited) { $helper.Kill() }
        $helper.Dispose()
    }
    $until = [DateTime]::UtcNow.AddSeconds(55)
    foreach ($name in $names) {
        $dest = Join-Path $RunDir "host/Received/$name"
        while (!(Test-Path -LiteralPath $dest) -and [DateTime]::UtcNow -lt $until) { Start-Sleep -Milliseconds 250 }
        if (!(Test-Path -LiteralPath $dest) -or (Get-FileHash -LiteralPath $dest).Hash -ne (Get-FileHash -LiteralPath (Join-Path $batch.FullName $name)).Hash) {
            throw "Received file differs from GUI selection: $name"
        }
    }
}
if (!(Find-Button $remote '安全')) { Button $remote '控制中心' }
Button $remote '安全'
Button $remote $endLockOn
Button $remote $endLockOff -WaitOnly
Snapshot $remote 'security-lock-off.png'
# WM_SYSCOMMAND / SC_CLOSE targets exactly the remote window, as its title-bar X does.
if (![DeskStreamLab.WindowCommands]::PostMessage($remote, 0x0112, [UIntPtr]0xf060, [IntPtr]::Zero)) {
    throw 'Could not send the system close command to the remote window.'
}
Wait-Window $Viewer $remoteTitle -Absent
if ((Wait-Window $Viewer $homeTitle) -ne $viewerHome) { throw 'System-close did not preserve the original home window.' }
$repetitions = if ($PreviewDir) { 4 } else { 1 }
foreach ($trial in 1..$repetitions) {
    Button $viewerHome '连接 host'
    $click = $connectClicks[$connectClicks.Count - 1]
    $remote = Wait-Window $Viewer $remoteTitle
    Button $remote '显示屏 2' -WaitOnly
    $until = [DateTime]::UtcNow.AddSeconds(20)
    do {
        $presented = Get-Content -LiteralPath (Join-Path $RunDir 'viewer-gui.jsonl') |
            ForEach-Object { $_ | ConvertFrom-Json } |
            Where-Object { $_.lab -and $_.stage -eq 'first_frame' -and $_.at_ms -ge $click } | Select-Object -First 1
        if ($presented) { break }
        Start-Sleep -Milliseconds 60
    } while ([DateTime]::UtcNow -lt $until)
    if (!$presented) { throw "Reconnect $trial never presented a new frame." }
    Button $remote '控制中心'
    if ($trial -eq 1) {
        Button $remote '安全'
        Button $remote $endLockOff -WaitOnly
    }
    Button $remote '退出远控'
    Wait-Window $Viewer $remoteTitle -Absent
    if ((Wait-Window $Viewer $homeTitle) -ne $viewerHome) { throw 'Reconnecting did not preserve the original home window.' }
}
$presentations = @(Get-Content -LiteralPath (Join-Path $RunDir 'viewer-gui.jsonl') |
    ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.lab -and $_.stage -eq 'first_frame' })
$clickToPicture = @(foreach ($click in $connectClicks) {
    $first = $presentations | Where-Object { $_.at_ms -ge $click } | Select-Object -First 1
    if (!$first) { throw 'The viewer did not report a presented frame after connecting.' }
    [long]$first.at_ms - $click
})
Write-Host "Local GUI connect-to-present milliseconds: $($clickToPicture -join ', ')"
if ($PreviewDir) {
    [ordered]@{
        click_to_first_present_ms = $clickToPicture
        client_sha256 = (Get-FileHash -LiteralPath $Viewer.Path -Algorithm SHA256).Hash
        tested_utc = [DateTime]::UtcNow.ToString('o')
        environment = 'Windows, two isolated localhost profiles, synthetic video and two virtual lab displays'
        device_navigation = $true
        minimum_home_size_dip = @(640,420)
        minimum_home_visible_actions = @('连接 host','向 host 传输文件','全部设备','本机设置')
        retained_home_window = $true
        separate_session_window = $true
        changing_decoded_video = [bool]$CheckVisibleVideo
        live_connection_overlay_windowed_fullscreen_click_through = [bool]$CheckVisibleVideo
        connection_overlay_hidden_across_reconnect = [bool]$CheckVisibleVideo
        quality_submenu_hit_test = [bool]$CheckVisibleVideo
        native_video_keyboard_focus_after_dismissal = [bool]$CheckVisibleVideo
        host_reported_rate_limits = @(120,60)
        screen_tab_and_next_screen = $true
        opened_quality_immediately_after_monitor_switch = $true
        changing_video_after_monitor_switch = [bool]$CheckVisibleVideo
        quality_choices = @('4K','30 fps','30 Mbps','自定义码率 31 Mbps')
        tools_opened = @('虚拟键盘','连接详情','文件传输')
        clicked_file_picker_and_verified_contents = [bool]$CheckFilePicker
        host_confirmed_exit_lock_after_reconnect = @($false, $true, $false)
        ended_through_menu = $true
        ended_through_window_close = $true
        reconnected_from_home = $true
        screenshots = $capturedScreenshots.ToArray()
    } | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $PreviewDir 'verification.json') -Encoding utf8
}
Write-Host 'PASS: device workspace, separate session HWND, decoded video, monitor switching, quality and tools menus, files, system close, and reconnect.'
