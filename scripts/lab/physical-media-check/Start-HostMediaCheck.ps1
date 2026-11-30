# Run on the signed-in Windows host. A synthetic source is available for checking this tool locally.
[CmdletBinding()]
param(
    [string]$AppDirectory = (Join-Path $env:ProgramFiles 'DeskStream'),
    [string]$ReportDirectory = (Join-Path $env:LOCALAPPDATA 'DeskStream-Diagnostics'),
    [switch]$Synthetic
)
$ErrorActionPreference = 'Stop'
$null = [IO.Directory]::CreateDirectory($ReportDirectory)
$reportFile = Join-Path $ReportDirectory ('host-media-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N').Substring(0,8) + '.json')
$report = [ordered]@{
    format=1; kind='host-local-media-check'; started_utc=[datetime]::UtcNow.ToString('o')
    source=if ($Synthetic) { 'generated-pattern-and-tone' } else { 'primary-desktop-and-system-loopback' }
    profile='low'; timeout_per_mode_s=60; result='started'; media_worker_sha256=$null; media=@()
}
function Save-Result {
    [IO.File]::WriteAllText($reportFile, ($report | ConvertTo-Json -Depth 8), [Text.UTF8Encoding]::new($false))
}
Write-Host "Report: $reportFile"
Save-Result
$failure = 'probe-startup-error'
try {
    $shared = Join-Path $PSScriptRoot 'Collect-GuestDiagnostics.ps1'
    if (!(Test-Path -LiteralPath $shared -PathType Leaf)) { $shared=Join-Path (Split-Path $PSScriptRoot -Parent) 'Collect-GuestDiagnostics.ps1' }
    . $shared -LibraryOnly
    $failure = 'runtime-missing'
    foreach ($relative in 'desk-media.exe','libopenh264.dll') {
        if (!(Test-Path -LiteralPath (Join-Path $AppDirectory $relative) -PathType Leaf)) { throw 'Missing runtime' }
    }
    $report.media_worker_sha256=(Get-FileHash -LiteralPath (Join-Path $AppDirectory 'desk-media.exe') -Algorithm SHA256).Hash.ToLowerInvariant()
    $device = ''
    if (!$Synthetic) {
        $failure = 'primary-display-unavailable'
        Add-Type -AssemblyName System.Windows.Forms
        $screen = [Windows.Forms.Screen]::PrimaryScreen
        if (!$screen -or [Diagnostics.Process]::GetCurrentProcess().SessionId -eq 0) { throw 'Use an interactive desktop' }
        $device = $screen.DeviceName
    }
    $failure = 'media-probe-error'
    foreach ($software in $false,$true) {
        $mode = if ($software) { 'software' } else { 'auto' }
        Write-Host "Testing $mode at 720p30 (up to 60 seconds)..."
        $probe=Test-MediaStartup -App $AppDirectory -Software $software -Device $device -TimeoutMs 60000 -Profile low -Synthetic:$Synthetic
        $report.media += $probe
        Save-Result
        $outcome = if ($probe.ready -and $probe.offers -gt 0) { 'PASS' } else { 'FAIL' }
        Write-Host ("{0}: {1}, ready={2}, offers={3}, encoder={4}, reason={5}" -f $mode,$outcome,$probe.ready,$probe.offers,$probe.encoder,$probe.stop_reason)
    }
    $count = @($report.media | Where-Object { $_.ready -and $_.offers -gt 0 }).Count
    $report.result = @('failed','one-mode-passed','both-modes-passed')[$count]
} catch {
    $report.result = $failure
    Write-Host "FAIL: $failure"
} finally {
    $report.finished_utc = [datetime]::UtcNow.ToString('o')
    Save-Result
    Write-Host "Report: $reportFile"
}
if ($report.result -ne 'both-modes-passed') { exit 1 }
