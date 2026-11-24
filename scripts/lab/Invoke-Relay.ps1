# Start, inspect or stop only the Ubuntu lab instance, leaving the WSL distribution running.
[CmdletBinding()]
param(
    [ValidateSet('Start','Status','Stop')] [string] $Action = 'Start',
    [ValidatePattern('^[a-zA-Z0-9_.-]+$')] [string] $Distro = 'Ubuntu',
    [string] $ToolPrefix,
    [string] $Archive
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path "$PSScriptRoot/../..").Path
Push-Location $repo
try {
    $command = @('-d', $Distro, '--exec', 'python3', 'scripts/lab/relay.py')
    if ($Action -ne 'Start') {
        & wsl.exe @command ($Action.ToLowerInvariant())
        if ($LASTEXITCODE) { throw "Ubuntu relay $Action failed." }
        return
    }
    $running = & wsl.exe @command status 2>$null
    if ($LASTEXITCODE -eq 0) { $running; return }
    $prepare = @('prepare')
    if ($ToolPrefix) { $prepare += @('--tool-prefix', $ToolPrefix) }
    if ($Archive) { $prepare += @('--archive', $Archive) }
    & wsl.exe @command @prepare
    if ($LASTEXITCODE) { throw 'Preparing the private Ubuntu relay failed.' }
    $launch = Start-Process -FilePath wsl.exe -ArgumentList ($command + 'serve') `
        -WorkingDirectory $repo -WindowStyle Hidden -PassThru
    for ($attempt = 0; $attempt -lt 25; $attempt++) {
        Start-Sleep -Milliseconds 400
        if ($launch.HasExited) { throw 'Relay stopped during startup. Inspect the private per-service Ubuntu logs.' }
        $result = & wsl.exe @command status 2>$null
        if ($LASTEXITCODE -eq 0) { $result; return }
    }
    throw 'Relay did not report healthy in time. Inspect the private Ubuntu logs.'
} finally {
    Pop-Location
}
