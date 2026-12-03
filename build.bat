@echo off
setlocal
title Flash Health - build
cd /d "%~dp0"

where cargo >nul 2>&1
if errorlevel 1 (
  echo Rust is not installed. Install it from https://rustup.rs and run this again.
  pause
  exit /b 1
)

rem Version comes from Cargo.toml (the line: version = "x.y.z")
for /f "tokens=2 delims==" %%v in ('findstr /b /c:"version" Cargo.toml') do set "VER=%%v"
set "VER=%VER: =%"
set "VER=%VER:"=%"
echo Flash Health %VER%

echo.
echo [1/2] Building Flash Health (release)...
cargo build --release --bin FlashHealth
if errorlevel 1 goto :fail

if not exist dist mkdir dist
copy /y target\release\FlashHealth.exe dist\FlashHealth.exe >nul
echo       Portable app: dist\FlashHealth.exe

echo.
echo [2/2] Building the setup wizard...
rem The setup has FlashHealth.exe built into it, so it must come second.
cargo build --release --bin FlashHealth-Setup --features installer
if errorlevel 1 goto :fail

del /q dist\FlashHealth-Setup-*.exe >nul 2>&1
copy /y target\release\FlashHealth-Setup.exe "dist\FlashHealth-Setup-%VER%.exe" >nul
echo       Installer: dist\FlashHealth-Setup-%VER%.exe
echo       Running it over an older install updates it in place.

echo.
echo Done. Files are in "%~dp0dist"
pause
exit /b 0

:fail
echo.
echo Build failed - copy the error above and send it over.
pause
exit /b 1
