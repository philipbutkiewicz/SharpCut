@echo off
rem Sets the MSVC and FFmpeg build environment in the calling shell. Variables: docs/OPERATIONS.md.
rem No labels here: cmd can miss them in files with LF line ends.
set "SHARPCUT_NEED_VS=1"
if not defined SHARPCUT_VCVARS where cl.exe >nul 2>nul && set "SHARPCUT_NEED_VS="
set "SHARPCUT_VCVARS_NAME=vcvars64.bat"
for /f %%I in ('cd /d "%~dp0.." ^&^& rustc -vV 2^>nul ^| findstr /c:"host: aarch64"') do set "SHARPCUT_VCVARS_NAME=vcvarsarm64.bat"
rem vswhere by name: cmd strips the quotes of a command path that has parentheses.
set "PATH=%PATH%;%ProgramFiles(x86)%\Microsoft Visual Studio\Installer"
if defined SHARPCUT_NEED_VS if not defined SHARPCUT_VCVARS for /f "delims=" %%I in ('vswhere.exe -latest -products * -find VC\Auxiliary\Build\%SHARPCUT_VCVARS_NAME% 2^>nul') do set "SHARPCUT_VCVARS=%%I"
if defined SHARPCUT_NEED_VS if not defined SHARPCUT_VCVARS echo MSVC not found: set SHARPCUT_VCVARS to the %SHARPCUT_VCVARS_NAME% of Visual Studio or its Build Tools & exit /b 1
if defined SHARPCUT_NEED_VS if not exist "%SHARPCUT_VCVARS%" echo SHARPCUT_VCVARS: no file at "%SHARPCUT_VCVARS%" & exit /b 1
if defined SHARPCUT_NEED_VS call "%SHARPCUT_VCVARS%" >nul
set "SHARPCUT_NEED_VS="
set "SHARPCUT_VCVARS_NAME="
if not defined FFMPEG_DIR echo FFMPEG_DIR is not set: point it at an FFmpeg 8 shared development build with include, lib and bin & exit /b 1
if not exist "%FFMPEG_DIR%\include\libavcodec" echo FFMPEG_DIR: no include\libavcodec in "%FFMPEG_DIR%" & exit /b 1
if defined LIBCLANG_PATH if not exist "%LIBCLANG_PATH%" echo LIBCLANG_PATH: "%LIBCLANG_PATH%" does not exist & exit /b 1
set "PATH=%FFMPEG_DIR%\bin;%PATH%"
exit /b 0
