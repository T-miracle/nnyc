[CmdletBinding()]
param([int]$Port=8787, [switch]$Release, [switch]$NoBuild, [switch]$SmokeTest, [string]$BinaryDir, [string]$SignalPath,
    [switch]$CheckFilePicker, [switch]$CheckVisibleVideo, [string]$Python='python', [string]$PreviewDir)
$ErrorActionPreference = 'Stop'
if (($CheckFilePicker -or $CheckVisibleVideo -or $PreviewDir) -and !$SmokeTest) { throw 'GUI checks require -SmokeTest.' }
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$flavor = if ($Release) { 'release' } else { 'debug' }
$bin = if ($BinaryDir) { (Resolve-Path $BinaryDir).Path } else { Join-Path $projectRoot "target/$flavor" }
if ($BinaryDir -and !$NoBuild) { throw 'Use -NoBuild when choosing an existing binary directory.' }
if (-not $NoBuild) {
    Push-Location $projectRoot
    try {
        . ./crates/media/env.ps1
        $buildArgs = @('build','--locked','--workspace')
        if ($Release) { $buildArgs += '--release' }
        & cargo @buildArgs
        if ($LASTEXITCODE -ne 0) { throw 'Cargo build failed' }
    } finally { Pop-Location }
} elseif (!(Test-Path (Join-Path $bin 'libopenh264.dll'))) {
    . (Join-Path $projectRoot 'crates/media/env.ps1')
}
$signal = if ($SignalPath) { (Resolve-Path $SignalPath).Path } else { Join-Path $bin 'desk-signal.exe' }
$client = Join-Path $bin 'desk-client.exe'
if (!(Test-Path $signal) -or !(Test-Path $client)) { throw "Missing programs in $bin" }
$runDir = Join-Path $projectRoot ('.local/' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $runDir | Out-Null
$db = Join-Path $runDir 'account.sqlite3'
$secretBytes = New-Object byte[] 32
$rng = [Security.Cryptography.RandomNumberGenerator]::Create()
try { $rng.GetBytes($secretBytes) } finally { $rng.Dispose() }
$password = [Convert]::ToBase64String($secretBytes)
$user = 'demo'
$password | & $signal --db $db user add $user
if ($LASTEXITCODE -ne 0) { throw 'Unable to create demo account' }
function New-AppProcess([string]$program, [string[]]$arguments, [switch]$ConsolePipe) {
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = $program
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    # Values are generated local names and Windows paths; double quotes cannot appear in them.
    $start.Arguments = ($arguments | ForEach-Object { '"' + $_ + '"' }) -join ' '
    if ($ConsolePipe) {
        $start.RedirectStandardInput=$true; $start.RedirectStandardOutput=$true
        $start.StandardInputEncoding=[Text.UTF8Encoding]::new($false)
        $start.StandardOutputEncoding=[Text.UTF8Encoding]::new($false)
    }
    [Diagnostics.Process]::Start($start)
}
function Send-Line($process,$command) {
    $process.StandardInput.WriteLine(($command | ConvertTo-Json -Depth 6 -Compress))
    $process.StandardInput.Flush()
}
$service = New-AppProcess $signal @('--db',$db,'serve','--listen',"127.0.0.1:$Port")
$windows = @()
try {
    $url = "http://127.0.0.1:$Port"
    for ($i=0; $i -lt 50; $i++) {
        if ($service.HasExited) { throw 'Test service stopped. Pick an unused -Port.' }
        try { $health = Invoke-RestMethod "$url/healthz" -TimeoutSec 1; if ($health.status -eq 'ok') { break } } catch {}
        Start-Sleep -Milliseconds 120
    }
    foreach ($name in @('host','viewer')) {
        $profileDir = Join-Path $runDir $name
        $cliArgs = @('--lab','--profile',$profileDir)
        $setup = New-AppProcess $client ($cliArgs + '--console') -ConsolePipe
        try {
            $ready = $setup.StandardOutput.ReadLine() | ConvertFrom-Json
            if ($ready.type -ne 'ready') { throw 'Client failed to initialize' }
            Send-Line $setup @{cmd='login';server=$url;user=$user;password=$password;name=$name}
            $view = $null
            for ($i=0;$i -lt 80;$i++){
                Send-Line $setup @{cmd='inspect'}
                $view = ($setup.StandardOutput.ReadLine() | ConvertFrom-Json).view
                if ($view.signed -and $view.online) { break }
                Start-Sleep -Milliseconds 100
            }
            if (!$view.online) { throw "Enrollment failed: $($view.status)" }
            Send-Line $setup @{cmd='allow';enabled=($name -eq 'host')}
            Send-Line $setup @{cmd='quit'}
            if (!$setup.WaitForExit(5000)) { throw 'Profile initialization timed out' }
        } finally { if (!$setup.HasExited) { $setup.Kill() }; $setup.Dispose() }
        if ($SmokeTest) { $cliArgs += @('--session-report', (Join-Path $runDir "$name-gui.jsonl")) }
        $windows += New-AppProcess $client $cliArgs
    }
    if ($SmokeTest) {
        & (Join-Path $PSScriptRoot 'lab/test-client-windows.ps1') -HostProcess $windows[0] -Viewer $windows[1] `
            -RunDir $runDir -CheckFilePicker:$CheckFilePicker -CheckVisibleVideo:$CheckVisibleVideo -Python $Python -PreviewDir $PreviewDir
        foreach ($p in $windows) { [void]$p.CloseMainWindow() }
    } else {
        Write-Host '在主控窗口中选择 host，然后点「进入桌面」。关闭两个客户端后，本地服务会退出。'
    }
    foreach ($p in $windows) { $p.WaitForExit() }
} finally {
    foreach ($p in $windows) {
        if (!$p.HasExited) {
            [void]$p.CloseMainWindow()
            if (!$p.WaitForExit(3000)) { $p.Kill($true); $p.WaitForExit() }
        }
        $p.Dispose()
    }
    if (!$service.HasExited) { $service.Kill(); $service.WaitForExit() }
    $service.Dispose()
}
