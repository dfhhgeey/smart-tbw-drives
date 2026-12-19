@echo off
setlocal
cd /d "%~dp0"

set "EXE=%~dp0target\release\smart-tbw-drives.exe"

if not exist "%EXE%" (
    echo Building release binary...
    where cargo >nul 2>&1
    if errorlevel 1 (
        echo [ERROR] Rust/cargo not found in PATH.
        pause
        exit /b 1
    )
    cargo build --release
    if errorlevel 1 (
        echo [ERROR] Build failed.
        pause
        exit /b 1
    )
)

echo Starting smart-tbw-drives...
"%EXE%" --config "%~dp0config.json"
if errorlevel 1 (
    echo.
    pause
)
