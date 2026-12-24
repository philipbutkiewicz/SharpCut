@echo off
rem Builds and tests the portable zip and the installer. Usage: scripts\win-package.bat <test video>
setlocal
if "%~1"=="" echo usage: scripts\win-package.bat ^<test video^> & exit /b 1
set "VIDEO=%~f1"
call "%~dp0win-env.bat" || exit /b 1
cd /d "%~dp0.." || exit /b 1
if not defined CARGO_TARGET_DIR set "CARGO_TARGET_DIR=%CD%\target"
rem No +crt-static: the prebuilt ONNX Runtime needs the dynamic C runtime.
cargo build --release -p sharpcut-app || exit /b 1
rem Started from PowerShell 7, Windows PowerShell inherits its module path and cannot load its own modules.
set "PSModulePath="
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0win-package.ps1" -TestVideo "%VIDEO%"
