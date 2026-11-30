[CmdletBinding()]
param(
    [switch]$Release,
    [switch]$UseExistingBinaries,
    [string]$BinaryDir,
    [string]$Sdk,
    [string]$Iscc,
    [string]$OutputDir
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
foreach ($notice in @('THIRD-PARTY-RUST.txt','THIRD-PARTY-RUST.zip')) {
    if (!(Test-Path -LiteralPath (Join-Path $PSScriptRoot $notice) -PathType Leaf)) {
        throw "Missing Rust dependency notices: $notice"
    }
}
$cache = Join-Path $repo '.tools/installer'
$dist = if ($OutputDir) { $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDir) } else { Join-Path $repo 'dist' }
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

if (!$Sdk) { $Sdk = Join-Path $repo '.tools/native-codecs/sdk' }
$Sdk=(Resolve-Path -LiteralPath $Sdk).Path
$redist=Join-Path $cache 'vc/{tmp}/vc_redist.x64.exe'
$displayZip = Join-Path $repo '.tools/builtin-display/amyuni/usbmmidd_v2.zip'
Get-VerifiedFile $displayZip 'https://www.amyuni.com/downloads/usbmmidd_v2.zip' '629B51E9944762BAE73948171C65D09A79595CF4C771A82EBC003FBBA5B24F51'
Get-VerifiedFile $redist 'https://download.visualstudio.microsoft.com/download/pr/e9604e21-4b79-4096-a4b3-1b63d4b55b4d/CC0FF0EB1DC3F5188AE6300FAEF32BF5BEEBA4BDD6E8E445A9184072096B713B/VC_redist.x64.exe' 'CC0FF0EB1DC3F5188AE6300FAEF32BF5BEEBA4BDD6E8E445A9184072096B713B'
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
$defines = @("/DAppVersion=$version", "/DOutputName=$name", "/DOutputPath=$dist", "/DBinaryPath=$BinaryDir",
    "/DChineseTranslation=$chinese", "/DRedistPath=$redist", "/DSdkPath=$Sdk",
    "/DPrivacyMedia=$displayZip")
& $Iscc /Q @defines (Join-Path $PSScriptRoot 'DeskStream.iss')
if ($LASTEXITCODE -ne 0) { throw "Installer compilation failed ($LASTEXITCODE)." }
$ffmpegSource = Join-Path $cache 'ffmpeg-8.1.3.tar.xz'
$cachedSource = Join-Path $repo '.tools/native-codecs/ffmpeg.tar.xz'
if (Test-Path -LiteralPath $cachedSource) { $ffmpegSource = $cachedSource }
Get-VerifiedFile $ffmpegSource 'https://ffmpeg.org/releases/ffmpeg-8.1.3.tar.xz' '7138D28C96D9D3E3AF4EE3D8CAD72741F8FFB40DA90C1112235DEA3ECD3178A3'
Copy-Item -LiteralPath $ffmpegSource -Destination (Join-Path $dist "DeskStream-$version-codec-source.tar.xz")
$file = Join-Path $dist "$name.exe"
$digest = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
[IO.File]::WriteAllText("$file.sha256", "$digest  $name.exe" + [Environment]::NewLine)
Write-Output "$file ($digest)"
