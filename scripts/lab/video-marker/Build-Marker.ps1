param([string]$Sdk, [string]$Output = "$PSScriptRoot/../../../.local/latency-marker")
$ErrorActionPreference = 'Stop'
. "$PSScriptRoot/../../../crates/media/env.ps1" -Sdk $Sdk
$vswhere = "${env:ProgramFiles(x86)}/Microsoft Visual Studio/Installer/vswhere.exe"
$vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$vs) { throw 'The GStreamer marker requires MSVC x64 Build Tools.' }
Import-Module "$vs/Common7/Tools/Microsoft.VisualStudio.DevShell.dll"
Enter-VsDevShell -VsInstallPath $vs -SkipAutomaticLocation -DevCmdArguments '-arch=x64 -host_arch=x64'
$dest = [IO.Directory]::CreateDirectory($Output).FullName
$obj = Join-Path $dest 'gstdeskmarker.obj'
$dll = Join-Path $dest 'gstdeskmarker.dll'
& cl.exe /nologo /LD /O2 /std:c11 /utf-8 /MD "/Fo$obj" "/I$sdkRoot/include/gstreamer-1.0" "/I$sdkRoot/include/glib-2.0" "/I$sdkRoot/lib/glib-2.0/include" "$PSScriptRoot/gstdeskmarker.c" /link "/LIBPATH:$sdkRoot/lib" gstreamer-1.0.lib gstvideo-1.0.lib glib-2.0.lib gobject-2.0.lib "/OUT:$dll" "/IMPLIB:$dest/gstdeskmarker.lib"
if ($LASTEXITCODE -ne 0) { throw 'GStreamer marker compile failed.' }
Get-Item -LiteralPath $dll
