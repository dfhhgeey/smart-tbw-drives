@echo off
setlocal
cd /d "%~dp0"

set "EXE=%~dp0target\release\smart-tbw-drives.exe"

if not exist "%EXE%" (
    echo Building release binary...
    cargo build --release
    if errorlevel 1 (
        pause
        exit /b 1
    )
)

"%EXE%" --config "%~dp0config.json" --check
echo.
pause
