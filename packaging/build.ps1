[CmdletBinding()]
param(
    [switch]$Release,
    [switch]$UseExistingBinaries,
    [string]$BinaryDir,
    [string]$Sdk,
    [string]$GStreamerInstaller = "$env:LOCALAPPDATA/Deskstream/sdk/gst.exe",
    [string]$Iscc
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
foreach ($notice in @('THIRD-PARTY-RUST.txt','THIRD-PARTY-RUST.zip')) {
    if (!(Test-Path -LiteralPath (Join-Path $PSScriptRoot $notice) -PathType Leaf)) {
        throw "Missing Rust dependency notices: $notice"
    }
}
$cache = Join-Path $repo '.tools/installer'
$dist = Join-Path $repo 'dist'
New-Item -ItemType Directory -Force -Path $cache,$dist | Out-Null
$extractor = (Get-Command innounp.exe -ErrorAction Stop).Source

function Get-VerifiedFile([string]$Path, [string]$Url, [string]$Hash) {
    if (!(Test-Path -LiteralPath $Path -PathType Leaf)) {
        $parent = Split-Path $Path -Parent
        New-Item -ItemType Directory -Force -Path $parent | Out-Null
        $partial = "$Path.partial-$([Guid]::NewGuid().ToString('N'))"
        try {
            Invoke-WebRequest -Uri $Url -OutFile $partial
            if ((Get-FileHash -LiteralPath $partial).Hash -ne $Hash) { throw "Unexpected downloaded SHA-256 for $Url" }
            Move-Item -LiteralPath $partial -Destination $Path
        } finally {
            if (Test-Path -LiteralPath $partial) { Remove-Item -LiteralPath $partial }
        }
    }
    if ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -ne $Hash) {
        throw "Unexpected SHA-256 for $Path"
    }
}

function Expand-Installer([string]$Archive, [string]$Destination, [string[]]$Masks) {
    New-Item -ItemType Directory -Path $Destination -Force | Out-Null
    & $extractor -x -y -b -q "-d$Destination" $Archive @Masks | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "Cannot unpack $Archive ($LASTEXITCODE)." }
}

Get-VerifiedFile $GStreamerInstaller 'https://gstreamer.freedesktop.org/data/pkg/windows/1.28.9/msvc/gstreamer-1.0-msvc-x86_64-1.28.9.exe' 'CE4008705E8C6FE92803535B82FB3D6551E183F438E6EF26682AC4D0ACA61076'
if (!$UseExistingBinaries -and !$Sdk) {
    $Sdk = Join-Path (Split-Path $GStreamerInstaller -Parent) '1.28.9/{app}'
    if (!(Test-Path -LiteralPath (Join-Path $Sdk 'lib/pkgconfig/gstreamer-webrtc-1.0.pc'))) {
        Expand-Installer $GStreamerInstaller (Split-Path $Sdk -Parent) @()
    }
}
if (!$UseExistingBinaries) {
    $Sdk = (Resolve-Path -LiteralPath $Sdk).Path
    if ((Get-Content -LiteralPath (Join-Path $Sdk 'share/versions.txt') -TotalCount 1) -ne 'cerbero 1.28.9') {
        throw 'The installer requires the GStreamer 1.28.9 MSVC x64 SDK.'
    }
}
$redist = Join-Path $cache 'vc/{tmp}/vc_redist.x64.exe'
if (!(Test-Path -LiteralPath $redist)) {
    Expand-Installer $GStreamerInstaller (Join-Path $cache 'vc') @('{tmp}\vc_redist.x64.exe')
}
if ((Get-FileHash -LiteralPath $redist).Hash -ne 'CC0FF0EB1DC3F5188AE6300FAEF32BF5BEEBA4BDD6E8E445A9184072096B713B') {
    throw 'Unexpected bundled Microsoft Visual C++ redistributable.'
}
if (!$Iscc) {
    $compilerArchive = Join-Path $cache 'innosetup-6.7.3.exe'
    Get-VerifiedFile $compilerArchive 'https://github.com/jrsoftware/issrc/releases/download/is-6_7_3/innosetup-6.7.3.exe' '9C73C3BAE7ED48D44112A0F48E66742C00090BDB5BEF71D9D3C056C66E97B732'
    $Iscc = Join-Path $cache '{app}/ISCC.exe'
    if (!(Test-Path -LiteralPath $Iscc)) { Expand-Installer $compilerArchive $cache @() }
}
$chinese = Join-Path $cache 'ChineseSimplified.isl'
Get-VerifiedFile $chinese 'https://raw.githubusercontent.com/jrsoftware/issrc/is-6_7_3/Files/Languages/Unofficial/ChineseSimplified.isl' '7D544B9BB1D142CFA11F2E5D3CC8ABE2E55F8E066C5124E3772675AA236E1278'
$profile = if ($Release) { 'release' } else { 'debug' }
if (!$BinaryDir) { $BinaryDir = Join-Path $repo "target/$profile" }
if (!$UseExistingBinaries) {
    . (Join-Path $repo 'crates/media/env.ps1') -Sdk $Sdk
    $params = @('build', '--locked', '--manifest-path', (Join-Path $repo 'Cargo.toml'),
        '--target-dir', (Join-Path $repo 'target'), '-p','desk-client','-p','desk-media','-p','desk-windows')
    if ($Release) { $params += '--release' }
    & cargo @params
    if ($LASTEXITCODE -ne 0) { throw 'Desktop build failed.' }
}
$BinaryDir = (Resolve-Path -LiteralPath $BinaryDir).Path
foreach ($binary in @('desk-client.exe','desk-media.exe','desk-service.exe')) {
    if (!(Test-Path -LiteralPath (Join-Path $BinaryDir $binary) -PathType Leaf)) { throw "$binary is missing from $BinaryDir" }
}
$workspace = Get-Content -LiteralPath (Join-Path $repo 'Cargo.toml') -Raw
$version = [regex]::Match($workspace, '(?m)^\s*version\s*=\s*"([0-9]+\.[0-9]+\.[0-9]+)"').Groups[1].Value
if (!$version) { throw 'Cannot find a numeric workspace version.' }
$name = "DeskStream-$version-windows-x64"
if (!$Release) { $name += '-debug' }
$runtimeStage = Join-Path $cache ('runtime-' + [Guid]::NewGuid().ToString('N'))
try {
    # Package only files unpacked from the pinned archive, independent of optional locally installed SDK plugins.
    $masks = @('{app}\bin\*.dll','{app}\bin\gst-inspect-1.0.exe','{app}\bin\gspawn-win64-helper*.exe',
        '{app}\lib\gstreamer-1.0\*.dll','{app}\lib\gio\modules\*.dll','{app}\libexec\gstreamer-1.0\gst-plugin-scanner.exe',
        '{app}\etc\*','{app}\share\licenses\*','{app}\share\gstreamer-1.0\presets\*','{app}\share\versions.txt')
    Expand-Installer $GStreamerInstaller $runtimeStage $masks
    $payload = Join-Path $runtimeStage '{app}'
    $defines = @("/DAppVersion=$version", "/DOutputName=$name", "/DOutputPath=$dist", "/DBinaryPath=$BinaryDir",
        "/DChineseTranslation=$chinese", "/DRedistPath=$redist", "/DSdkPath=$payload")
    & $Iscc /Q @defines (Join-Path $PSScriptRoot 'DeskStream.iss')
    if ($LASTEXITCODE -ne 0) { throw "Installer compilation failed ($LASTEXITCODE)." }
} finally {
    if (Test-Path -LiteralPath $runtimeStage) {
        $resolved = (Resolve-Path -LiteralPath $runtimeStage).Path
        $prefix = (Resolve-Path -LiteralPath $cache).Path.TrimEnd('\') + '\runtime-'
        if (!$resolved.StartsWith($prefix,[StringComparison]::OrdinalIgnoreCase)) { throw 'Unexpected runtime staging directory.' }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
}
$file = Join-Path $dist "$name.exe"
$digest = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
[IO.File]::WriteAllText("$file.sha256", "$digest  $name.exe" + [Environment]::NewLine)
Write-Output "$file ($digest)"
