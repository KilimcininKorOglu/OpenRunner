@echo off
rem Builds the static ICU libraries on a GitHub-hosted Windows machine.
rem Usage: tools\icu\build-msvc.cmd ^<x64^|arm64^> ^<target^>
setlocal
for /f "usebackq delims=" %%i in (`"%ProgramFiles(x86)%\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -property installationPath`) do set "VS=%%i"
call "%VS%\VC\Auxiliary\Build\vcvarsall.bat" %1
if errorlevel 1 exit /b 1
rem The shell of MSYS2 keeps the compiler on PATH and stays in this directory.
set MSYS2_PATH_TYPE=inherit
set CHERE_INVOKING=1
set MSYSTEM=MSYS
C:\msys64\usr\bin\bash.exe -lc "[ -x /usr/bin/make ] || pacman -Sy --noconfirm make"
if errorlevel 1 exit /b 1
C:\msys64\usr\bin\bash.exe -lc "tools/icu/build-msvc.sh %2"
