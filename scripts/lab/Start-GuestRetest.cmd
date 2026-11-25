@echo off
setlocal
title DeskStream - Guest retest
set "ps=%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe"
if defined PROCESSOR_ARCHITEW6432 set "ps=%SystemRoot%\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
"%ps%" -NoLogo -NoProfile -ExecutionPolicy Bypass -File "%~dp0Start-GuestRetest.ps1"
set "result=%errorlevel%"
if not "%result%"=="0" pause
exit /b %result%
