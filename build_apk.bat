@echo off
setlocal
cd /d "%~dp0" || exit /b 1
call build_so.bat
if errorlevel 1 exit /b 1
call gradlew.bat -PtgwsProduction=true --no-configuration-cache :app:stageGithubRelease
if errorlevel 1 exit /b 1
echo Signed APKs: app\release\VERSION\TGWS-VERSION-{Universal,ARM64,ARM32}.apk
