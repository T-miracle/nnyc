# Fetch the checksum from Microsoft's current public x64 list before using any media.
[CmdletBinding(DefaultParameterSetName = 'Info')]
param(
    [Parameter(Mandatory, ParameterSetName = 'Check')][string]$IsoPath,
    [Parameter(Mandatory, ParameterSetName = 'Download')][uri]$DownloadUri,
    [Parameter(ParameterSetName = 'Download')]
    [string]$Directory = (Join-Path $env:LOCALAPPDATA 'DeskStream-Lab\media')
)

$ErrorActionPreference = 'Stop'
$page = 'https://www.microsoft.com/zh-cn/software-download/windows11'
$html = (Invoke-WebRequest -UseBasicParsing -Uri $page -TimeoutSec 45).Content
# Match exactly the multi-edition Simplified Chinese row (there is another Pro-specific row).
$language = [regex]::Unescape('\u7b80\u4f53\u4e2d\u6587')
$pattern = '(?is)<td\b[^>]*>\s*' + $language + '\s+64-bit\s*</td>\s*<td\b[^>]*>\s*([0-9a-f]{64})\s*</td>'
$matchesFound = [regex]::Matches($html, $pattern)
if ($matchesFound.Count -ne 1) {
    throw "Cannot identify one official Simplified Chinese multi-edition x64 checksum on $page"
}
$expected = $matchesFound[0].Groups[1].Value.ToUpperInvariant()

if ($PSCmdlet.ParameterSetName -eq 'Info') {
    return [pscustomobject]@{ Source = $page; Language = 'zh-CN'; Architecture = 'x64'; SHA256 = $expected }
}

if ($PSCmdlet.ParameterSetName -eq 'Download') {
    if ($DownloadUri.Scheme -ne 'https' -or -not $DownloadUri.IsDefaultPort -or
        $DownloadUri.DnsSafeHost -notlike '*.microsoft.com' -or $DownloadUri.UserInfo) {
        throw 'Use the HTTPS x64 ISO download link issued by the official Microsoft download page.'
    }
    $null = New-Item -ItemType Directory -Force -Path $Directory
    $name = 'Windows11-zhCN-x64-' + $expected.Substring(0,12)
    $finalPath = Join-Path $Directory ($name + '.iso')
    if (Test-Path -LiteralPath $finalPath -PathType Leaf) {
        $IsoPath = $finalPath
    } else {
        $IsoPath = $finalPath + '.part'
        $lock = [IO.File]::Open(($finalPath + '.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
        try {
            # A link expires; ask the public page for a new link and resume the same release.
            & curl.exe --silent --show-error --fail --location --proto '=https' --proto-redir '=https' --retry 2 --continue-at - --output $IsoPath $DownloadUri.AbsoluteUri
            if ($LASTEXITCODE -ne 0) { throw "Microsoft ISO download failed (curl $LASTEXITCODE). Partial file: $IsoPath" }
            if ((Get-FileHash -LiteralPath $IsoPath -Algorithm SHA256).Hash -ne $expected) {
                throw "Partial file has a different SHA256 from Microsoft. Inspect $IsoPath before retrying."
            }
            [IO.File]::Move($IsoPath, $finalPath)
            $IsoPath = $finalPath
            return [pscustomobject]@{ Source = $page; Language = 'zh-CN'; Architecture = 'x64'; SHA256 = $expected; Bytes = (Get-Item -LiteralPath $IsoPath).Length; Path = $IsoPath }
        } finally { $lock.Dispose() }
    }
}

$file = Get-Item -LiteralPath $IsoPath -ErrorAction Stop
if ($file.PSIsContainer -or $file.Extension -ine '.iso') { throw 'An ISO file is required.' }
if ((Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash -ne $expected) {
    throw "ISO is not the current Microsoft Simplified Chinese multi-edition x64 release: $($file.FullName)"
}
[pscustomobject]@{ Source = $page; Language = 'zh-CN'; Architecture = 'x64'; SHA256 = $expected; Bytes = $file.Length; Path = $file.FullName }
