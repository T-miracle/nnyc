param(
    [int]$ViewerProcessId, [ValidateRange(1,16384)][int]$VideoWidth=1920,
    [ValidateRange(1,16384)][int]$VideoHeight=1080, [ValidateRange(20,1000)][int]$Samples=50,
    [string]$Report=(Join-Path $env:TEMP ("DeskStream-physical-input-" + [guid]::NewGuid().ToString('N') + '.jsonl')),
    [switch]$CompileOnly, [switch]$FixtureMessages, [switch]$SelfTest, [switch]$ReadMarker,
    [ValidateRange(0,1000)][int]$CadenceMs=0
)
$ErrorActionPreference='Stop'
if ($CadenceMs -and (!$FixtureMessages -or $ReadMarker -or $Samples -ne 50 -or $CadenceMs -lt 100)) {
    throw 'Cadence mode requires -FixtureMessages, 50 samples, and a cadence of 100 to 1000 ms.'
}
if ($PSVersionTable.PSEdition -eq 'Core') {
    $arguments=@('-NoProfile','-STA','-File',$PSCommandPath,'-ViewerProcessId',$ViewerProcessId,'-VideoWidth',$VideoWidth,'-VideoHeight',$VideoHeight,'-Samples',$Samples,'-Report',$Report,'-CadenceMs',$CadenceMs)
    if ($CompileOnly) { $arguments+='-CompileOnly' }
    if ($FixtureMessages) { $arguments+='-FixtureMessages' }
    if ($SelfTest) { $arguments+='-SelfTest' }
    if ($ReadMarker) { $arguments+='-ReadMarker' }
    & "$env:WINDIR/System32/WindowsPowerShell/v1.0/powershell.exe" @arguments
    exit $LASTEXITCODE
}
Add-Type -TypeDefinition (Get-Content -Raw -Encoding UTF8 -LiteralPath "$PSScriptRoot/VisibleMeasurement.cs") -ReferencedAssemblies System.Drawing,System.Web.Extensions,System.Core
if ($SelfTest) { [VisibleMeasurement]::SelfTest() }
elseif ($ReadMarker) {
    if ($ViewerProcessId -le 0) { throw 'Specify the PID of the existing DeskStream viewer.' }
    [VisibleMeasurement]::ReadMarkerOnce($ViewerProcessId,$VideoWidth,$VideoHeight)
}
elseif (!$CompileOnly) {
    if ($ViewerProcessId -le 0) { throw 'Specify the PID of the existing DeskStream viewer.' }
    Write-Output "Report: $Report"
    [VisibleMeasurement]::Measure($ViewerProcessId,$VideoWidth,$VideoHeight,$Samples,[IO.Path]::GetFullPath($Report),[bool]$FixtureMessages,$CadenceMs)
}
