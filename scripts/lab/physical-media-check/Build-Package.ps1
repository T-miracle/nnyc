# Ship the launcher and just the three shared probe functions from the Hyper-V diagnostic script.
[CmdletBinding()]
param([string]$Destination)
$ErrorActionPreference='Stop'
if (!$Destination) { $Destination=Join-Path $PSScriptRoot '..\..\..\dist\DeskStream-Host-Media-Check.zip' }
$source=Join-Path $PSScriptRoot '..\Collect-GuestDiagnostics.ps1'
$errors=$null
$ast=[Management.Automation.Language.Parser]::ParseFile($source,[ref]$null,[ref]$errors)
if ($errors) { throw 'The source probe did not parse.' }
$names=@('Get-ErrorCategory','Read-MediaLine','Test-MediaStartup')
$functions=@($ast.EndBlock.Statements | Where-Object { $_ -is [Management.Automation.Language.FunctionDefinitionAst] -and $_.Name -cin $names })
if (($functions.Name -join ',') -cne ($names -join ',')) { throw 'Expected media probe functions missing.' }
Add-Type -AssemblyName System.IO.Compression,System.IO.Compression.FileSystem
$file=[IO.Path]::GetFullPath($Destination)
$null=[IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($file))
$temp=[IO.Path]::GetTempFileName()
try {
    $archive=[IO.Compression.ZipFile]::Open($temp,[IO.Compression.ZipArchiveMode]::Update)
    try {
        foreach ($name in 'Start-HostMediaCheck.cmd','Start-HostMediaCheck.ps1') {
            $null=[IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive,(Join-Path $PSScriptRoot $name),$name)
        }
        $entry=$archive.CreateEntry('Collect-GuestDiagnostics.ps1')
        $writer=[IO.StreamWriter]::new($entry.Open(),[Text.UTF8Encoding]::new($true))
        try {
            $writer.WriteLine('param([switch]$LibraryOnly)')
            foreach ($f in $functions) { $writer.WriteLine($f.Extent.Text) }
        } finally { $writer.Dispose() }
    } finally { $archive.Dispose() }
    [IO.File]::Copy($temp,$file,$true)
} finally { [IO.File]::Delete($temp) }
Write-Output $file
