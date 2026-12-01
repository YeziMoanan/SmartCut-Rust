@echo off
setlocal
set "smartcut_shell=%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe"
if /i "%~1"=="--prepare-only" goto prepare
"%smartcut_shell%" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "%~dp0Start-SmartCut.ps1"
if not errorlevel 1 exit /b 0
echo.
echo SmartCut could not start. See the message above, then run this file again.
pause
exit /b 1
:prepare
"%smartcut_shell%" -NoLogo -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "%~dp0Start-SmartCut.ps1" -PrepareOnly
exit /b %errorlevel%
