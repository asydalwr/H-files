@echo off
setlocal EnableExtensions EnableDelayedExpansion

:: ============================================================================
:: H-files 1.0.0 - One-Click Windows Installer Builder (Inno Setup)
:: Place this script in the root of the H-files repository (next to installer\).
:: Put your built hay.exe (or hay-1.0.0.exe) inside dist\ and double-click.
:: ============================================================================

cd /d "%~dp0"

set "APP_VERSION=1.0.0"
set "ARCH=x64"
set "ISS_FILE=installer\hay.iss"
set "DIST_DIR=dist"
set "TARGET_EXE=%DIST_DIR%\hay-%APP_VERSION%.exe"
set "SETUP_EXE=%DIST_DIR%\h-files-%APP_VERSION%-setup.exe"

echo.
echo ============================================================================
echo   H-files %APP_VERSION% (%ARCH%) - Building Windows Installer
echo ============================================================================
echo.

:: 1. Verify installer\hay.iss exists
if not exist "%ISS_FILE%" (
    echo [ERROR] Could not find "%ISS_FILE%".
    echo         Make sure build-setup.bat is placed in the root H-files folder
    echo         (the folder that contains installer\hay.iss and dist\).
    goto :fail
)

:: 2. Verify built hay.exe exists in dist\ (accept hay-1.0.0.exe or hay.exe)
if not exist "%DIST_DIR%" mkdir "%DIST_DIR%"

if exist "%TARGET_EXE%" (
    echo [OK] Found "%TARGET_EXE%".
) else if exist "%DIST_DIR%\hay.exe" (
    echo [INFO] Found "%DIST_DIR%\hay.exe" - copying to "%TARGET_EXE%"...
    copy /y "%DIST_DIR%\hay.exe" "%TARGET_EXE%" >nul
    if errorlevel 1 (
        echo [ERROR] Failed to copy "%DIST_DIR%\hay.exe" to "%TARGET_EXE%".
        goto :fail
    )
    echo [OK] Prepared "%TARGET_EXE%".
) else if exist "target\release\hay.exe" (
    echo [INFO] Found "target\release\hay.exe" - copying to "%TARGET_EXE%"...
    copy /y "target\release\hay.exe" "%TARGET_EXE%" >nul
    if errorlevel 1 (
        echo [ERROR] Failed to copy "target\release\hay.exe" to "%TARGET_EXE%".
        goto :fail
    )
    echo [OK] Prepared "%TARGET_EXE%".
) else (
    echo [ERROR] Missing built executable in "%DIST_DIR%\".
    echo         Please copy your built hay.exe into "%CD%\%DIST_DIR%\hay.exe"
    echo         (or "%CD%\%TARGET_EXE%") and run this script again.
    goto :fail
)

:: 3. Locate ISCC.exe (Inno Setup 7 or 6.7.4+)
set "ISCC="
call :find_iscc

if not defined ISCC (
    echo [INFO] Inno Setup ^(ISCC.exe^) was not found. Attempting installation...
    where winget >nul 2>&1
    if not errorlevel 1 (
        echo [INFO] Installing Inno Setup via winget ^(JRSoftware.InnoSetup^)...
        winget install --id JRSoftware.InnoSetup -e --accept-package-agreements --accept-source-agreements
        call :find_iscc
    ) else (
        echo [WARN] winget is not available on this machine.
    )
)

:: 4. Fallback: download and run official Inno Setup installer if winget failed
if not defined ISCC (
    echo [INFO] Trying official Inno Setup installer download as fallback...
    set "IS_TMP=%TEMP%\innosetup-installer.exe"
    powershell -NoProfile -ExecutionPolicy Bypass -Command ^
        "try { [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; Invoke-WebRequest -Uri 'https://jrsoftware.org/download.php/is.exe' -OutFile '%IS_TMP%' -UseBasicParsing; exit 0 } catch { exit 1 }"
    if not errorlevel 1 (
        if exist "%IS_TMP%" (
            echo [INFO] Running official Inno Setup installer ^(silent^)...
            "%IS_TMP%" /SP- /SILENT /NORESTART
            del /f /q "%IS_TMP%" >nul 2>&1
            call :find_iscc
        )
    )
)

if not defined ISCC (
    echo [ERROR] Could not locate or install Inno Setup ^(ISCC.exe^).
    echo         Please install Inno Setup 6.7.4 or 7 manually from:
    echo         https://jrsoftware.org/isdl.php
    echo         Then run build-setup.bat again.
    goto :fail
)

echo [OK] Using Inno Setup compiler: "%ISCC%"
echo.

:: 5. Compile installer\hay.iss -> dist\hay-1.0.0-setup.exe
echo [INFO] Running ISCC...
echo        "%ISCC%" /DAppVersion=%APP_VERSION% /DArch=%ARCH% /DSourceExe=..\%TARGET_EXE% /O..\%DIST_DIR% "%ISS_FILE%"
echo.
"%ISCC%" /DAppVersion=%APP_VERSION% /DArch=%ARCH% /DSourceExe=..\%TARGET_EXE% /O..\%DIST_DIR% "%ISS_FILE%"
if errorlevel 1 (
    echo.
    echo [ERROR] Inno Setup compilation failed ^(exit code %errorlevel%^).
    echo         Check the compiler output above ^(ensure Inno Setup version is 6.7.4 or newer^).
    goto :fail
)

:: 6. Verify output setup.exe
if not exist "%SETUP_EXE%" (
    echo [ERROR] Compilation finished, but "%SETUP_EXE%" was not found.
    goto :fail
)

for %%F in ("%SETUP_EXE%") do set "SETUP_SIZE=%%~zF"
echo.
echo ============================================================================
echo   SUCCESS! Installer created:
echo   %CD%\%SETUP_EXE%
echo   Size: %SETUP_SIZE% bytes
echo ============================================================================
echo.
pause
exit /b 0

:find_iscc
for %%P in (
    "%ProgramFiles(x86)%\Inno Setup 7\ISCC.exe"
    "%ProgramFiles%\Inno Setup 7\ISCC.exe"
    "%LOCALAPPDATA%\Programs\Inno Setup 7\ISCC.exe"
    "%ProgramFiles(x86)%\Inno Setup 6\ISCC.exe"
    "%ProgramFiles%\Inno Setup 6\ISCC.exe"
    "%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe"
) do (
    if not defined ISCC if exist %%~P set "ISCC=%%~P"
)
if not defined ISCC (
    for /f "delims=" %%I in ('where iscc 2^>nul') do (
        if not defined ISCC set "ISCC=%%I"
    )
)
exit /b 0

:fail
echo.
echo ============================================================================
echo   BUILD FAILED. See the error message above.
echo ============================================================================
echo.
pause
exit /b 1
