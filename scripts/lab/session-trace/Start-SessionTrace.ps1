# Start the normal foreground GUI with a trace and the installed private media runtime.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][ValidateSet('Host','Viewer')][string]$Role,
    [switch]$CheckOnly
)
$ErrorActionPreference = 'Stop'

# Rust holds an exclusive Windows byte-range lock on running.lock for the lifetime of a client.
function Test-ProfileBusy([string]$Directory) {
    $lock = Join-Path $Directory 'running.lock'
    if (![IO.File]::Exists($lock)) { return $false }
    $file = $null
    try {
        $file = [IO.File]::Open($lock,[IO.FileMode]::Open,[IO.FileAccess]::ReadWrite,[IO.FileShare]::ReadWrite)
        $file.Lock(0,1)
        $file.Unlock(0,1)
        return $false
    } catch [IO.IOException] {
        if (($_.Exception.HResult -band 0xffff) -in 32,33) { return $true }
        if ($_.Exception -is [IO.FileNotFoundException]) { return $false }
        throw
    } finally {
        if ($null -ne $file) { $file.Dispose() }
    }
}

$bin = Join-Path $PSScriptRoot 'bin'
$client = Join-Path $bin 'desk-client.exe'
foreach ($file in 'desk-client.exe','desk-media.exe','desk-service.exe') {
    if (!(Test-Path -LiteralPath (Join-Path $bin $file) -PathType Leaf)) { throw "Extract the complete ZIP. Missing bin\$file." }
}
$codecRoot = if (Test-Path -LiteralPath (Join-Path $bin 'libopenh264.dll')) { $bin } else { Join-Path $env:ProgramFiles 'DeskStream' }
if (!(Test-Path -LiteralPath (Join-Path $codecRoot 'libopenh264.dll'))) { throw 'Missing DeskStream native codec runtime' }
$env:Path = $codecRoot + ';' + $env:Path
$base = Join-Path $env:LOCALAPPDATA 'DeskStream-Diagnostics'
$profileDir = if ($Role -eq 'Viewer') {
    Join-Path $env:LOCALAPPDATA 'DeskStream-Cloud\link.namichong.com\viewer'
} else {
    Join-Path $env:LOCALAPPDATA 'DeskStream'
}
$name = '{0}-{1}-{2}.jsonl' -f $Role,(Get-Date -Format 'yyyyMMdd-HHmmss'),[guid]::NewGuid().ToString('N').Substring(0,8)
$report = Join-Path $base $name
$arguments = @('--session-report',('"' + $report + '"'))
if ($Role -eq 'Viewer') { $arguments += @('--viewer-only','--profile',('"' + $profileDir + '"')) }
if ($CheckOnly) {
    $help = & $client --help | Out-String
    if ($LASTEXITCODE -ne 0 -or !$help.Contains('--handshake-report') -or !$help.Contains('--session-report')) {
        throw 'This client does not support the expected diagnostic interfaces.'
    }
    $output = @('{"type":"init","muted":true,"headless":true}', '{"type":"close"}') | & (Join-Path $bin 'desk-media.exe') viewer
    if ($LASTEXITCODE -ne 0 -or !($output -match '"type":"ready"') -or ($output -match '"type":"error"')) {
        throw 'Packaged media worker could not initialize the headless receiver.'
    }
    Write-Output "PASS. $Role launcher, trace client, installed media runtime and headless receiver."
    return
}
if (!(Test-Path -LiteralPath $profileDir -PathType Container)) {
    Write-Host "No existing $Role profile in $profileDir. Sign in normally in the GUI at https://link.namichong.com."
}
if (Test-ProfileBusy $profileDir) {
    Write-Host 'PROFILE_BUSY. Close the current DeskStream window using X when no session is active. Keep your account signed in.'
    Write-Host 'Waiting up to 90 seconds for that profile. If a background host holds it continuously, report PROFILE_BUSY.'
    $wait = [Diagnostics.Stopwatch]::StartNew()
    while ((Test-ProfileBusy $profileDir) -and $wait.Elapsed.TotalSeconds -lt 90) { Start-Sleep -Milliseconds 200 }
    if (Test-ProfileBusy $profileDir) { throw 'PROFILE_BUSY. The existing client still owns the profile.' }
}
$null = [IO.Directory]::CreateDirectory($base)
Write-Host "Report: $report"
$process = Start-Process -FilePath $client -ArgumentList $arguments -WorkingDirectory $bin -PassThru
try {
    $wait = [Diagnostics.Stopwatch]::StartNew()
    while ($wait.Elapsed.TotalSeconds -lt 20) {
        if ($process.HasExited) {
            if (Test-ProfileBusy $profileDir) { throw 'PROFILE_BUSY. Another client acquired the profile before launch.' }
            throw "DeskStream exited during startup (exit $($process.ExitCode))."
        }
        if ([IO.File]::Exists($report)) {
            Write-Host "$Role trace is open. Keep the DeskStream GUI open during the test. An empty report before connecting is expected."
            return
        }
        Start-Sleep -Milliseconds 150
    }
    throw "The client has not created its report yet. Check the DeskStream window and the report path above."
} finally {
    $process.Dispose()
}
