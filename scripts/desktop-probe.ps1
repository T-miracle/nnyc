param(
    [int]$Monitor = 0,
    [ValidateRange(0, 86400)][int]$Seconds = 0,
    [string]$Log = (Join-Path $env:TEMP ('deskstream-probe-' + [guid]::NewGuid().ToString('N') + '.jsonl'))
)
$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSEdition -eq 'Core') {
    & "$env:WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -STA -File $PSCommandPath -Monitor $Monitor -Seconds $Seconds -Log $Log
    exit $LASTEXITCODE
}
$source = Get-Content -Raw -Encoding UTF8 (Join-Path $PSScriptRoot 'DesktopProbe.cs')
Add-Type -TypeDefinition $source -ReferencedAssemblies System.Windows.Forms,System.Drawing,System.Web.Extensions
Write-Output ("Probe log: " + [IO.Path]::GetFullPath($Log))
[DesktopProbe]::Run($Monitor, $Seconds, [IO.Path]::GetFullPath($Log))
