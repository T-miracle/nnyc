[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$BinaryDir,
    [string]$Signal,
    [string]$SessionBinaryDir,
    [string]$Python = 'python',
    [string]$Report,
    [switch]$Ui,
    [switch]$CheckDeviceQuality,
    [switch]$CheckSessionCenter,
    [switch]$KeepExtracted
)
$ErrorActionPreference = 'Stop'
$installerPath = (Resolve-Path -LiteralPath $Installer).Path
$expected = ((Get-Content -LiteralPath "$installerPath.sha256" -Raw).Trim() -split '\s+')[0]
if ((Get-FileHash -LiteralPath $installerPath).Hash -ne $expected) { throw 'Installer hash mismatch.' }
$extractor = (Get-Command innounp.exe).Source
if ($Signal) {
    $signalPath = (Resolve-Path -LiteralPath $Signal).Path
    $pythonPath = (Get-Command $Python -ErrorAction Stop).Source
}
$checkRoot = Join-Path ([IO.Path]::GetTempPath()) ('deskstream-verify-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $checkRoot | Out-Null
$oldPath = $env:Path
try {
    & $extractor -x -a -y -b -q "-d$checkRoot" $installerPath | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not unpack installer.' }
    $app = Join-Path $checkRoot '{app}'
    foreach ($exe in @('desk-client.exe','desk-media.exe','desk-service.exe')) {
        if ((Get-FileHash -LiteralPath (Join-Path $app $exe)).Hash -ne
            (Get-FileHash -LiteralPath (Join-Path $BinaryDir $exe)).Hash) { throw "Wrong packaged binary: $exe" }
    }
    $clientInfo = [Diagnostics.FileVersionInfo]::GetVersionInfo((Join-Path $app 'desk-client.exe'))
    $setupInfo = [Diagnostics.FileVersionInfo]::GetVersionInfo($installerPath)
    # Inno Setup pads version-resource strings to a fixed width.
    if ($clientInfo.ProductName.Trim() -ne 'NN远程' -or $clientInfo.FileDescription.Trim() -ne 'NN远程' -or
        $setupInfo.ProductName.Trim() -ne 'NN远程') { throw 'Packaged application branding is missing or outdated.' }
    Add-Type -AssemblyName System.Drawing
    $clientIcon = [Drawing.Icon]::ExtractAssociatedIcon((Join-Path $app 'desk-client.exe'))
    $setupIcon = [Drawing.Icon]::ExtractAssociatedIcon($installerPath)
    try {
        if (!$clientIcon -or !$setupIcon) { throw 'A packaged application icon is missing.' }
    } finally {
        if ($clientIcon) { $clientIcon.Dispose() }
        if ($setupIcon) { $setupIcon.Dispose() }
    }
    Write-Output 'Verified NN application and installer product metadata and icons.'
    foreach ($file in @('firewall.ps1','service.ps1','lock-console.ps1','privacy-display.ps1','THIRD-PARTY-RUST.txt','THIRD-PARTY-RUST.zip','THIRD-PARTY.txt','THIRD-PARTY-WEBRTC.txt')) {
        if ((Get-FileHash -LiteralPath (Join-Path $app $file)).Hash -ne
            (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot $file)).Hash) { throw "Wrong packaged file: $file" }
    }
    $components = @{
        'components\display\usbmmidd_v2.zip' = '629B51E9944762BAE73948171C65D09A79595CF4C771A82EBC003FBBA5B24F51'
    }
    foreach ($part in $components.GetEnumerator()) {
        if ((Get-FileHash -LiteralPath (Join-Path $app $part.Key)).Hash -ne $part.Value) { throw "Wrong host component: $($part.Key)" }
    }
    if (Get-ChildItem -LiteralPath $checkRoot -Recurse -File | Where-Object { $_.Name -match '(?i)tightvnc|^tvn(server|viewer)\.exe$' }) {
        throw 'The installer contains an external VNC component.'
    }
    $env:Path = "$app;$env:SystemRoot\System32;$env:SystemRoot"
    if ((Test-Path -LiteralPath (Join-Path $app 'gstreamer')) -or
        (Get-ChildItem -LiteralPath $app -Recurse -File | Where-Object Name -Match '^((lib)?gst|gstreamer).*(dll|exe)$')) { throw 'Unexpected GStreamer runtime in the installer.' }
    foreach ($name in 'avcodec-62.dll','avutil-60.dll','swscale-9.dll','libopenh264.dll','libvpl.dll') {
        if (!(Test-Path -LiteralPath (Join-Path $app $name))) { throw "Missing native codec: $name" }
    }
    $versionOutput = & (Join-Path $app 'desk-client.exe') --version | Out-String
    if ($LASTEXITCODE -ne 0 -or $versionOutput -notmatch 'desk-client') { throw 'Packaged desktop client failed to launch.' }
    # An extracted package is deliberately outside the trusted installation directory.
    # Check OS notifications here; authenticate the helper after full installation.
    $consoleReport = & (Join-Path $app 'desk-client.exe') --check-session-notifications | Out-String
    if ($LASTEXITCODE -ne 0 -or $consoleReport -notmatch 'Windows') {
        throw 'The packaged client could not subscribe to native Windows session notifications.'
    }
    Write-Output 'Verified native Windows session notifications and absence of the TightVNC package.'
    & (Join-Path $app 'desk-service.exe') --has-privacy-display
    if ($LASTEXITCODE -notin @(0,2)) { throw 'Packaged read-only privacy display probe failed.' }
    # Random extraction paths have no installed firewall policy. Exercise the packaged decoder
    # offline here and reserve ICE for a session on the installed, configured path.
    $runtime = & (Join-Path $app 'desk-media.exe') check-runtime | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0 -or $runtime.type -ne 'runtime_checked' -or !$runtime.decoder -or $runtime.backend -ne 'libwebrtc') {
        throw 'Failed the packaged offline media runtime check.'
    }
    Write-Output "Verified SHA-256, packaged executables and notices, native runtime isolation, and offline H.264 decoding ($($runtime.decoder))."
    $worker = Join-Path $app 'desk-media.exe'
    $extractedPolicy = & $worker firewall-check | ConvertFrom-Json
    if ($LASTEXITCODE -eq 2 -and $extractedPolicy.permit -eq $false) {
        $init = @{type='init'; headless=$true; muted=$true} | ConvertTo-Json -Compress
        $events = @(@($init, '{"type":"close"}') | & $worker viewer | ConvertFrom-Json)
        if ($LASTEXITCODE -ne 0 -or $events.Count -ne 1 -or $events[0].type -ne 'startup_blocked') {
            throw 'Expected a single policy refusal at an unconfigured extraction path.'
        }
        Write-Output 'Verified the media worker checks Windows network policy before ICE.'
    } elseif ($LASTEXITCODE -ne 0 -or $extractedPolicy.permit -ne $true) {
        throw 'Packaged Windows network policy check failed to produce a result.'
    }
    $repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
    if ($Ui) { & (Join-Path $repo 'scripts/test-ui.ps1') -BinDir $app }
    if ($Signal) {
        $sessionDir = if ($SessionBinaryDir) { (Resolve-Path -LiteralPath $SessionBinaryDir).Path } else { $BinaryDir }
        foreach ($name in @('desk-client.exe','desk-media.exe')) {
            if ((Get-FileHash -LiteralPath (Join-Path $sessionDir $name)).Hash -ne (Get-FileHash -LiteralPath (Join-Path $app $name)).Hash) {
                throw "Session executable differs from the verified package: $name"
            }
        }
        $mediaPath = (Resolve-Path -LiteralPath (Join-Path $sessionDir 'desk-media.exe')).Path
        $policy = & (Join-Path $app 'desk-media.exe') firewall-check $mediaPath | ConvertFrom-Json
        if ($LASTEXITCODE -ne 0 -or $policy.permit -ne $true) {
            throw "Network verification skipped before launch for $mediaPath. $($policy.message)"
        }
        $params = @((Join-Path $repo 'scripts/test_session.py'), '--signal', $signalPath, '--bin-dir', $sessionDir)
        if ($CheckDeviceQuality) { $params += '--check-device-quality' }
        if ($CheckSessionCenter) { $params += '--check-session-center' }
        if ($Report) { $params += @('--report', $Report) }
        & $pythonPath @params
        if ($LASTEXITCODE -ne 0) { throw 'Packaged end-to-end session failed.' }
    }
    if ($KeepExtracted) { Write-Output $app }
} finally {
    $env:Path = $oldPath
    if (!$KeepExtracted) {
        $tempPrefix = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\deskstream-verify-'
        $target = (Resolve-Path -LiteralPath $checkRoot).Path
        if (!$target.StartsWith($tempPrefix, [StringComparison]::OrdinalIgnoreCase)) { throw 'Unexpected verification folder.' }
        Remove-Item -LiteralPath $target -Recurse -Force
    }
}
