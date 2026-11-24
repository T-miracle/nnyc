[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$BinaryDir,
    [string]$Signal,
    [string]$Python = 'python',
    [string]$Report,
    [switch]$Ui,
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
$plugins = $env:GST_PLUGIN_SYSTEM_PATH_1_0
$extra = $env:GST_PLUGIN_PATH_1_0
$registry = $env:GST_REGISTRY_1_0
$scanner = $env:GST_PLUGIN_SCANNER_1_0
try {
    & $extractor -x -y -b -q "-d$checkRoot" $installerPath | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Could not unpack installer.' }
    $app = Join-Path $checkRoot '{app}'
    foreach ($exe in @('desk-client.exe','desk-media.exe','desk-service.exe')) {
        if ((Get-FileHash -LiteralPath (Join-Path $app $exe)).Hash -ne
            (Get-FileHash -LiteralPath (Join-Path $BinaryDir $exe)).Hash) { throw "Wrong packaged binary: $exe" }
    }
    foreach ($notice in @('THIRD-PARTY-RUST.txt','THIRD-PARTY-RUST.zip')) {
        if ((Get-FileHash -LiteralPath (Join-Path $app $notice)).Hash -ne
            (Get-FileHash -LiteralPath (Join-Path $PSScriptRoot $notice)).Hash) { throw "Wrong packaged notices: $notice" }
    }
    $root = Join-Path $app 'gstreamer'
    $env:Path = "$(Join-Path $root 'bin');$env:SystemRoot\System32;$env:SystemRoot"
    $env:GST_PLUGIN_SYSTEM_PATH_1_0 = Join-Path $root 'lib/gstreamer-1.0'
    $env:GST_PLUGIN_PATH_1_0 = ''
    $env:GST_REGISTRY_1_0 = Join-Path $checkRoot 'registry.bin'
    $env:GST_PLUGIN_SCANNER_1_0 = Join-Path $root 'libexec/gstreamer-1.0/gst-plugin-scanner.exe'
    $inspect = Join-Path $root 'bin/gst-inspect-1.0.exe'
    foreach ($element in @('webrtcbin','nicesrc','d3d11screencapturesrc','gdiscreencapsrc','x264enc','avdec_h264','opusenc','rtph264pay','wasapi2src','interaudiosrc')) {
        & $inspect --exists $element
        if ($LASTEXITCODE -ne 0) { throw "Packaged GStreamer element unavailable: $element" }
    }
    $versionOutput = & (Join-Path $app 'desk-client.exe') --version | Out-String
    if ($LASTEXITCODE -ne 0 -or $versionOutput -notmatch 'desk-client') { throw 'Packaged desktop client failed to launch.' }
    & (Join-Path $app 'desk-service.exe') --has-privacy-display
    if ($LASTEXITCODE -notin @(0,2)) { throw 'Packaged read-only privacy display probe failed.' }
    $output = @('{"type":"init","headless":true,"muted":true}', '{"type":"close"}') | & (Join-Path $app 'desk-media.exe') viewer
    if ($LASTEXITCODE -ne 0 -or ($output -join ' ') -match '"type":"error"') { throw "Packaged WebRTC viewer initialization failed: $output" }
    Write-Output "Verified SHA-256, three packaged executables, desktop and software video plugins, desk-client and the headless media viewer."
    $repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
    if ($Ui) { & (Join-Path $repo 'scripts/test-ui.ps1') -BinDir $app }
    if ($Signal) {
        $params = @((Join-Path $repo 'scripts/test_session.py'), '--signal', $signalPath, '--bin-dir', $app)
        if ($Report) { $params += @('--report', $Report) }
        & $pythonPath @params
        if ($LASTEXITCODE -ne 0) { throw 'Packaged end-to-end session failed.' }
    }
    if ($KeepExtracted) { Write-Output $app }
} finally {
    $env:Path = $oldPath
    $env:GST_PLUGIN_SYSTEM_PATH_1_0 = $plugins
    $env:GST_PLUGIN_PATH_1_0 = $extra
    $env:GST_REGISTRY_1_0 = $registry
    $env:GST_PLUGIN_SCANNER_1_0 = $scanner
    if (!$KeepExtracted) {
        $tempPrefix = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\') + '\deskstream-verify-'
        $target = (Resolve-Path -LiteralPath $checkRoot).Path
        if (!$target.StartsWith($tempPrefix, [StringComparison]::OrdinalIgnoreCase)) { throw 'Unexpected verification folder.' }
        Remove-Item -LiteralPath $target -Recurse -Force
    }
}
