@echo off
setlocal DisableDelayedExpansion
cd /d "%~dp0"
echo Nova browser connector for the current Windows user
echo Register this folder for Chrome, Edge and Firefox?
choice /C YN /M "Continue"
if errorlevel 2 exit /b 0
if not exist "nova-host.exe" goto error
if not exist "nova.exe" goto error
if not exist "Chromium-host.json" goto error
if not exist "Firefox-host.json" goto error
reg add "HKCU\Software\Google\Chrome\NativeMessagingHosts\org.nova.rust.download" /ve /t REG_SZ /d "%~dp0Chromium-host.json" /f || goto error
reg add "HKCU\Software\Microsoft\Edge\NativeMessagingHosts\org.nova.rust.download" /ve /t REG_SZ /d "%~dp0Chromium-host.json" /f || goto error
reg add "HKCU\Software\Mozilla\NativeMessagingHosts\org.nova.rust.download" /ve /t REG_SZ /d "%~dp0Firefox-host.json" /f || goto error
echo Registered. Load the extension as described in START HERE.txt.
pause
exit /b 0
:error
echo Setup failed. Extract the complete folder before running setup.
pause
exit /b 1
