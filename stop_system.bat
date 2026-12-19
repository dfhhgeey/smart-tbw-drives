@echo off
setlocal
cd /d "%~dp0"

net session >nul 2>&1
if errorlevel 1 (
    echo Requesting Administrator rights to stop SmartTbwDrives...
    powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -WorkingDirectory '%~dp0' -Verb RunAs"
    exit /b
)

set "EXE=%~dp0target\release\smart-tbw-drives.exe"
set "TASK=SmartTbwDrives"

echo Sending stop signal to smart-tbw-drives...
if exist "%EXE%" (
    "%EXE%" --stop
)
timeout /t 2 /nobreak >nul

echo Stopping and removing scheduled task %TASK%...
schtasks /End /TN "%TASK%" >nul 2>&1
schtasks /Delete /TN "%TASK%" /F >nul 2>&1

echo Done. Virtual drives unmounted.
pause
