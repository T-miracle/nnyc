# Default execution is a read-only preflight. Run the mutation pass inside a clean, disposable Windows guest.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Installer,
    [switch]$RunInDisposableVm
)
$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Platform -ne 'Win32NT' -or ![Environment]::Is64BitProcess) {
    throw 'Run from a 64-bit Windows PowerShell session.'
}
$installerPath = (Resolve-Path -LiteralPath $Installer).Path
$expected = ((Get-Content -LiteralPath "$installerPath.sha256" -Raw).Trim() -split '\s+')[0]
$actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $installerPath).Hash
if ($expected -notmatch '^[A-Fa-f0-9]{64}$' -or $actual -ne $expected) { throw 'Installer SHA-256 mismatch.' }
$computer = Get-CimInstance Win32_ComputerSystem
$isGuest = "$($computer.Manufacturer) $($computer.Model)" -match 'Virtual Machine|VMware|VirtualBox|QEMU|KVM|HVM domU|Parallels|Google Compute Engine'
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
$admin = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
$interactive = [Diagnostics.Process]::GetCurrentProcess().SessionId -ne 0
$app = Join-Path ([Environment]::GetFolderPath('ProgramFiles')) 'DeskStream'
$reg = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\DeskStream.Windows.x64_is1'
$shortcut = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) 'DeskStream.lnk'
$presence = Join-Path $app 'startup-status.json'
$uninstaller = Join-Path $app 'unins000.exe'
$serviceExe = Join-Path $app 'desk-service.exe'

function Get-DeskService {
    Get-CimInstance Win32_Service -Filter "Name='DeskStreamHost'"
}

function Test-Removed {
    $executables = if (Test-Path -LiteralPath $app) { @(Get-ChildItem -LiteralPath $app -Filter '*.exe' -Recurse -File) }
    return !(Get-DeskService) -and !(Test-Path -LiteralPath $reg) -and !(Test-Path -LiteralPath $presence) -and
        !(Test-Path -LiteralPath $shortcut) -and !($executables)
}

$clean = (Test-Removed) -and !(Test-Path -LiteralPath $app) -and !(Test-Path -LiteralPath (Join-Path $env:LOCALAPPDATA 'DeskStream/identity.dpapi'))
$supported = [Environment]::OSVersion.Version.Build -ge 17763
$preflight = [ordered]@{
    mode = 'read-only preflight'
    sha256 = $actual.ToLowerInvariant()
    osBuild = [Environment]::OSVersion.Version.Build
    guestModel = $computer.Model
    recognizedVm = $isGuest
    elevated = $admin
    interactiveSession = $interactive
    cleanInstallState = $clean
    canRunDisposableVmTest = $supported -and $isGuest -and $admin -and $interactive -and $clean
}
$preflight | ConvertTo-Json
if (!$RunInDisposableVm) { return }
if (!$preflight.canRunDisposableVmTest) { throw 'Installer acceptance requires a clean, recognized Windows VM and an elevated interactive 64-bit shell.' }

$evidence = Join-Path ([IO.Path]::GetTempPath()) ('deskstream-installer-vm-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $evidence | Out-Null
Write-Output "Installer evidence: $evidence"
$phases = [System.Collections.Generic.List[string]]::new()

function Invoke-Setup([string]$File, [string]$Phase, [string[]]$Extra) {
    $log = Join-Path $evidence "$Phase.log"
    $arguments = @('/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/SP-',('/LOG="' + $log + '"')) + $Extra
    $process = Start-Process -FilePath $File -ArgumentList $arguments -PassThru -Wait -WindowStyle Hidden
    if ($process.ExitCode -ne 0) { throw "$Phase failed with exit $($process.ExitCode). See $log" }
}

function Assert-Payload {
    foreach ($file in @('desk-client.exe','desk-media.exe','desk-service.exe','gstreamer/bin/gstreamer-1.0-0.dll','THIRD-PARTY-RUST.txt','THIRD-PARTY-RUST.zip','unins000.exe')) {
        if (!(Test-Path -LiteralPath (Join-Path $app $file) -PathType Leaf)) { throw "Missing installed file $file" }
    }
    if (!(Test-Path -LiteralPath $reg) -or !(Test-Path -LiteralPath $shortcut -PathType Leaf)) { throw 'Missing uninstall registration or Start menu shortcut.' }
    $version = & (Join-Path $app 'desk-client.exe') --version | Out-String
    if ($LASTEXITCODE -ne 0 -or $version -notmatch 'desk-client\s+\d') { throw 'Installed desktop executable failed its version check.' }
    & $serviceExe --has-privacy-display
    if ($LASTEXITCODE -notin @(0,2)) { throw 'Installed privacy display probe failed to enumerate Windows displays.' }
}

function Uninstall-Checked([string]$Phase) {
    Invoke-Setup $uninstaller $Phase @()
    $until = [DateTime]::UtcNow.AddSeconds(30)
    while (!(Test-Removed)) {
        if ([DateTime]::UtcNow -gt $until) { throw "$Phase left a service, registration, shortcut, presence config or executable behind." }
        Start-Sleep -Milliseconds 250
    }
    $phases.Add($Phase)
}

try {
    # The first install exercises the actual wizard default. The second is a fresh opt-in installation.
    Invoke-Setup $installerPath 'client-install' @()
    Assert-Payload
    if (Get-DeskService) { throw 'Client-only default unexpectedly registered DeskStreamHost.' }
    $phases.Add('client-install')
    Uninstall-Checked 'client-uninstall'

    Invoke-Setup $installerPath 'host-install' @('/TASKS=host')
    Assert-Payload
    $service = Get-DeskService
    if (!$service -or $service.State -ne 'Running' -or $service.StartMode -ne 'Auto' -or
        $service.StartName -notin @('LocalSystem','NT AUTHORITY\SYSTEM') -or $service.PathName -ne ('"' + $serviceExe + '"')) {
        throw 'Expected a running, automatic LocalSystem service pointing to the quoted installed desk-service.exe.'
    }
    $phases.Add('host-service-running')
    # Exercise the real elevated enrollment path with a synthetic loopback-only fixture.
    $inputFile = Join-Path $evidence 'fixture.json'
    $fixture = @{server='http://127.0.0.1:9'; device_id=[Guid]::NewGuid().ToString('D'); presence_secret=('A' * 43)}
    [IO.File]::WriteAllText($inputFile, ($fixture | ConvertTo-Json -Compress), [Text.UTF8Encoding]::new($false))
    & $serviceExe --enroll-status $inputFile
    if ($LASTEXITCODE -ne 0 -or !(Test-Path -LiteralPath $presence -PathType Leaf)) { throw 'Optional startup status configuration was not enrolled.' }
    $phases.Add('optional-status-enrolled')
    Uninstall-Checked 'host-uninstall'
    $report = [ordered]@{result='passed'; sha256=$actual.ToLowerInvariant(); phases=$phases.ToArray(); evidence=$evidence}
    $json = $report | ConvertTo-Json
    [IO.File]::WriteAllText((Join-Path $evidence 'result.json'),$json)
    Write-Output $json
} finally {
    if (Test-Path -LiteralPath $uninstaller -PathType Leaf) {
        # Exercise the product uninstaller even if a preceding assertion failed; keep its logs for diagnosis.
        try { Uninstall-Checked 'cleanup-after-failure' } catch { Write-Warning $_.Exception.Message }
    }
}
