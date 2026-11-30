param([string]$Sdk)
$ErrorActionPreference = 'Stop'
if (!$Sdk) { $Sdk = if ($env:DESKSTREAM_CODEC_SDK) { $env:DESKSTREAM_CODEC_SDK } else { Join-Path $PSScriptRoot '../../.tools/native-codecs/sdk' } }
$root = (Resolve-Path -LiteralPath $Sdk).Path
if (!(Test-Path -LiteralPath (Join-Path $root 'lib/avcodec.lib'))) { throw 'Build the native H.264 SDK with packaging/codecs first.' }
$env:DESKSTREAM_CODEC_SDK = $root
$env:Path = "$(Join-Path $root 'bin');$env:Path"
if (!(Get-Command sha256sum -ErrorAction SilentlyContinue)) {
    $gitRoot = Split-Path (Split-Path (Get-Command git.exe -ErrorAction Stop).Source)
    $coreutils = Join-Path $gitRoot 'usr/bin'
    if (Test-Path -LiteralPath (Join-Path $coreutils 'sha256sum.exe')) { $env:Path += ";$coreutils" }
}
