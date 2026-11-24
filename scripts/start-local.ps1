[CmdletBinding()]
param([int]$Port=8787, [switch]$Release, [switch]$NoBuild, [switch]$SmokeTest)
$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$flavor = if ($Release) { 'release' } else { 'debug' }
$bin = Join-Path $projectRoot "target/$flavor"
if (-not $NoBuild) {
    Push-Location $projectRoot
    try {
        . ./crates/media/env.ps1
        $buildArgs = @('build','--locked','--workspace')
        if ($Release) { $buildArgs += '--release' }
        & cargo @buildArgs
        if ($LASTEXITCODE -ne 0) { throw 'Cargo build failed' }
    } finally { Pop-Location }
} elseif (!(Test-Path (Join-Path $bin 'gstreamer/bin'))) {
    . (Join-Path $projectRoot 'crates/media/env.ps1')
}
$signal = Join-Path $bin 'desk-signal.exe'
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
    if ($ConsolePipe) { $start.RedirectStandardInput=$true; $start.RedirectStandardOutput=$true }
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
        $windows += New-AppProcess $client $cliArgs
    }
    if ($SmokeTest) {
        Add-Type -AssemblyName UIAutomationClient
        Add-Type -AssemblyName UIAutomationTypes
        function Invoke-DeskButton($window, [string]$name) {
            $until = [DateTime]::UtcNow.AddSeconds(25)
            while ([DateTime]::UtcNow -lt $until) {
                $window.Refresh()
                if ($window.HasExited) { throw 'GUI closed unexpectedly' }
                if ($window.MainWindowHandle -ne 0) {
                    $tree = [System.Windows.Automation.AutomationElement]::FromHandle($window.MainWindowHandle)
                    $condition = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty,$name)
                    $item = $tree.FindFirst([System.Windows.Automation.TreeScope]::Descendants,$condition)
                    if ($item) {
                        $item.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
                        return
                    }
                }
                Start-Sleep -Milliseconds 250
            }
            throw "Could not invoke DeskStream button: $name"
        }
        $viewer = $windows[1]
        Invoke-DeskButton $windows[0] '检测防窥驱动'
        Invoke-DeskButton $viewer '连接 host'
        Invoke-DeskButton $viewer '虚拟键盘'
        Invoke-DeskButton $viewer '显示设置'
        Invoke-DeskButton $viewer '4K60'
        Invoke-DeskButton $viewer '结束会话'
        Write-Host 'PASS: two GPUI windows, privacy driver check, device connect, virtual keyboard, stream settings, disconnect.'
        foreach ($p in $windows) { [void]$p.CloseMainWindow() }
    } else {
        Write-Host "In the viewer window, click '连接 host'. Close both app windows to stop the local service."
    }
    foreach ($p in $windows) { $p.WaitForExit() }
} finally {
    foreach ($p in $windows) { if (!$p.HasExited) { $p.CloseMainWindow() | Out-Null }; $p.Dispose() }
    if (!$service.HasExited) { $service.Kill(); $service.WaitForExit() }
    $service.Dispose()
}
