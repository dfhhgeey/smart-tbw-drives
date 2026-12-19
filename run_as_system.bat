@echo off
setlocal
cd /d "%~dp0"

net session >nul 2>&1
if errorlevel 1 (
    echo Requesting Administrator rights to start SmartTbwDrives as SYSTEM...
    powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -WorkingDirectory '%~dp0' -Verb RunAs"
    exit /b
)

set "EXE=%~dp0target\release\smart-tbw-drives.exe"
set "CFG=%~dp0config.json"
set "TASK=SmartTbwDrives"

if not exist "%EXE%" (
    echo Building release binary...
    cargo build --release
    if errorlevel 1 (
        pause
        exit /b 1
    )
)

echo Stopping previous instance (if running)...
"%EXE%" --stop >nul 2>&1
timeout /t 1 /nobreak >nul

echo Creating and starting scheduled task %TASK% as NT AUTHORITY\SYSTEM...
schtasks /Create /TN "%TASK%" /TR "\"%EXE%\" --config \"%CFG%\"" /SC ONSTART /RU "NT AUTHORITY\SYSTEM" /RL HIGHEST /F
if errorlevel 1 (
    echo [ERROR] Failed to create scheduled task.
    pause
    exit /b 1
)

schtasks /Run /TN "%TASK%"
if errorlevel 1 (
    echo [ERROR] Failed to start scheduled task.
    pause
    exit /b 1
)

timeout /t 3 /nobreak >nul
echo.
echo Checking mounted drives:
for %%L in (X Y) do (
    if exist %%L:\ (
        echo   [OK] Drive %%L:\ is mounted!
    ) else (
        echo   [ ]  Drive %%L:\ is not mounted yet
    )
)
echo.
echo Run stop_system.bat to stop and remove the task.
pause
