@echo off
setlocal
title DeskStream - Windows guest setup
set "entry=%ProgramW6432%\DeskStream-VM-Lab\stage\Initialize-GuestLab.ps1"
set "ps=%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe"
if defined PROCESSOR_ARCHITEW6432 set "ps=%SystemRoot%\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
if not exist "%entry%" (
  echo Guest setup files are missing. Stage them on this VM, then try again.
  pause
  exit /b 1
)
"%ps%" -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%entry%"
set "result=%errorlevel%"
pause
exit /b %result%
