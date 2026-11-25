param([string]$BinDir = (Join-Path $PSScriptRoot '../target/debug'))
$ErrorActionPreference = 'Stop'
$client = (Resolve-Path (Join-Path $BinDir 'desk-client.exe')).Path
$profilePath = Join-Path ([IO.Path]::GetTempPath()) ('desk-ui-' + [Guid]::NewGuid().ToString('N'))
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$state = New-Object Diagnostics.ProcessStartInfo
$state.FileName = $client
$state.Arguments = '--lab --profile "'+$profilePath+'"'
$state.UseShellExecute = $false
$state.CreateNoWindow = $true
$p = [Diagnostics.Process]::Start($state)
try {
    for ($i=0; $i -lt 100; $i++) {
        Start-Sleep -Milliseconds 120
        $p.Refresh()
        if ($p.HasExited) { throw "GPUI exited with code $($p.ExitCode)" }
        if ($p.MainWindowHandle -ne 0) { break }
    }
    if ($p.MainWindowHandle -eq 0) { throw 'GPUI did not create a visible main window' }
    $root = [System.Windows.Automation.AutomationElement]::FromHandle($p.MainWindowHandle)
    $names = @()
    for ($i=0; $i -lt 35; $i++) {
        $nodes = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
        $names = @($nodes | ForEach-Object { $_.Current.Name } | Where-Object { $_ })
        if ($names -contains '登录' -or $names -contains '用户名') { break }
        Start-Sleep -Milliseconds 100
    }
    [PSCustomObject]@{process='desk-client';title=$p.MainWindowTitle;childElements=$nodes.Count;accessibleNames=$names} | ConvertTo-Json -Depth 3
    if (!$p.MainWindowTitle.Contains('DeskStream')) { throw 'Unexpected window title' }
    if ($names -notcontains '登录' -and $names -notcontains '用户名') { throw 'Login controls not found through Windows UI Automation' }
} finally {
    if (!$p.HasExited) { [void]$p.CloseMainWindow(); if (!$p.WaitForExit(3500)) { $p.Kill(); $p.WaitForExit() } }
    $p.Dispose()
    # A fresh, non-enrolled test profile contains only the app's single-instance lock.
    $expected = [IO.Path]::GetFullPath($profilePath)
    $inside = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')+'\'
    if ($expected.StartsWith($inside,[StringComparison]::OrdinalIgnoreCase) -and (Split-Path $expected -Leaf) -match '^desk-ui-[a-f0-9]{32}$') {
        if (Test-Path -LiteralPath $expected) { Remove-Item -LiteralPath $expected -Recurse -Force }
    }
}
