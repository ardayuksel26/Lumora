@echo off
REM Pushes master to GitHub, then builds the installer and publishes the GitHub release.
cd /d "%~dp0.."
findstr /c:"TEST_OK" build-check.log >nul 2>&1
if errorlevel 1 (echo Once build-check.bat calistirilip testler gecmeli. & pause & exit /b 1)
git push origin master
if errorlevel 1 (echo git push basarisiz. & pause & exit /b 1)
echo Release basliyor, cikti release.log dosyasina yaziliyor (birkac dakika surer)...
where pwsh >nul 2>&1 && (set PS=pwsh) || (set PS=powershell)
%PS% -NoProfile -ExecutionPolicy Bypass -File "%~dp0publish-release.ps1" > release.log 2>&1
if errorlevel 1 (echo Release basarisiz, Claude release.log dosyasini okuyacak. & pause & exit /b 1)
echo Release tamam.
pause
