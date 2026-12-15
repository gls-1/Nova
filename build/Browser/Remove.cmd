@echo off
setlocal DisableDelayedExpansion
cd /d "%~dp0"
echo Nova browser connector for the current Windows user
echo Remove registration for this folder?
choice /C YN /M "Continue"
if errorlevel 2 exit /b 0
reg query "HKCU\Software\Google\Chrome\NativeMessagingHosts\org.nova.rust.download" /ve 2>nul | findstr /I /L /C:"%~dp0Chromium-host.json" >nul && reg delete "HKCU\Software\Google\Chrome\NativeMessagingHosts\org.nova.rust.download" /f
reg query "HKCU\Software\Microsoft\Edge\NativeMessagingHosts\org.nova.rust.download" /ve 2>nul | findstr /I /L /C:"%~dp0Chromium-host.json" >nul && reg delete "HKCU\Software\Microsoft\Edge\NativeMessagingHosts\org.nova.rust.download" /f
reg query "HKCU\Software\Mozilla\NativeMessagingHosts\org.nova.rust.download" /ve 2>nul | findstr /I /L /C:"%~dp0Firefox-host.json" >nul && reg delete "HKCU\Software\Mozilla\NativeMessagingHosts\org.nova.rust.download" /f
echo Removed. You can now remove the extension.
pause
exit /b 0
:error
echo Setup failed. Extract the complete folder before running setup.
pause
exit /b 1
