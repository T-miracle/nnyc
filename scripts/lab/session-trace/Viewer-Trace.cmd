@echo off
setlocal
title DeskStream - Viewer session trace
set "ps=%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe"
if defined PROCESSOR_ARCHITEW6432 set "ps=%SystemRoot%\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
"%ps%" -NoLogo -NoProfile -ExecutionPolicy RemoteSigned -File "%~dp0Start-SessionTrace.ps1" -Role Viewer
set "status=%errorlevel%"
pause
exit /b %status%
