@echo off
setlocal
title DeskStream - Local host media check
set "ps=%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe"
if defined PROCESSOR_ARCHITEW6432 set "ps=%SystemRoot%\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
"%ps%" -NoLogo -NoProfile -ExecutionPolicy RemoteSigned -File "%~dp0Start-HostMediaCheck.ps1"
set "result=%errorlevel%"
pause
exit /b %result%
