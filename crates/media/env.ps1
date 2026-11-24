param([string]$Sdk)
$ErrorActionPreference = 'Stop'
$roots = @(
    $Sdk,
    $env:GSTREAMER_1_0_ROOT_MSVC_X86_64,
    "$env:LOCALAPPDATA/Programs/gstreamer/1.0/msvc_x86_64",
    "$env:ProgramFiles/gstreamer/1.0/msvc_x86_64",
    'C:/gstreamer/1.0/msvc_x86_64',
    "$env:LOCALAPPDATA/Deskstream/sdk/1.28.9/{app}"
)
$sdkRoot = $roots | Where-Object {
    $_ -and (Test-Path -LiteralPath (Join-Path $_ 'lib/pkgconfig/gstreamer-webrtc-1.0.pc'))
} | Select-Object -First 1
if (!$sdkRoot) { throw 'Install the GStreamer MSVC x86_64 development SDK, then run . ./crates/media/env.ps1 -Sdk <path>.' }
$sdkRoot = (Resolve-Path -LiteralPath $sdkRoot).Path
$env:GSTREAMER_1_0_ROOT_MSVC_X86_64 = $sdkRoot
$env:PKG_CONFIG_PATH = "$sdkRoot/lib/pkgconfig;$env:PKG_CONFIG_PATH"
$env:Path = "$sdkRoot/bin;$env:Path"
$env:GST_PLUGIN_SCANNER_1_0 = Join-Path $sdkRoot 'libexec/gstreamer-1.0/gst-plugin-scanner.exe'
