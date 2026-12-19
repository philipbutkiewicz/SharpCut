@echo off
rem Runs a command in this checkout with the build environment: scripts\win-build.bat cargo build
setlocal
call "%~dp0win-env.bat" || exit /b 1
cd /d "%~dp0.." || exit /b 1
%*
