param([Parameter(Mandatory)][string]$Output)
$ErrorActionPreference = 'Stop'
$out = [IO.Directory]::CreateDirectory($Output).FullName
$source = Get-Item -LiteralPath (Join-Path $PSScriptRoot 'CaptureLabWindow.cpp')
$capture = Join-Path $out 'CaptureLabWindow.exe'
if (!(Test-Path -LiteralPath $capture) -or (Get-Item -LiteralPath $capture).LastWriteTimeUtc -lt $source.LastWriteTimeUtc) {
    $vswhere = "${env:ProgramFiles(x86)}/Microsoft Visual Studio/Installer/vswhere.exe"
    $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (!$vs) { throw 'Capturing GPU-composited lab windows requires the x64 Windows SDK and MSVC.' }
    Import-Module "$vs/Common7/Tools/Microsoft.VisualStudio.DevShell.dll"
    Enter-VsDevShell -VsInstallPath $vs -SkipAutomaticLocation -DevCmdArguments '-arch=x64 -host_arch=x64' | Out-Null
    & cl.exe /nologo /O2 /EHsc /std:c++17 /utf-8 "/Fo$out/CaptureLabWindow.obj" $source.FullName /link d3d11.lib windowsapp.lib user32.lib "/OUT:$capture" | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'Could not build the Windows Graphics Capture test helper.' }
}
$capture
