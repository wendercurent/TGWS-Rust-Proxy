@echo off
setlocal disableDelayedExpansion

echo === Building Rust proxy library for Android (cdylib) ===
echo === Architectures: arm64-v8a (SDK 21, 16KB), armeabi-v7a (SDK 21) ===
echo.

set "ROOT_DIR=%~dp0"

set "SDK_PATH=%ANDROID_SDK_ROOT%"
if not defined SDK_PATH set "SDK_PATH=%ANDROID_HOME%"
if defined SDK_PATH goto :SdkResolved
if not exist "%ROOT_DIR%local.properties" goto :SdkFromDefault
set "SDK_PATH="
for /f "usebackq delims=" %%A in (`powershell -NoProfile -Command "$bs=[string][char]92; $co=[string][char]58; $l=(Get-Content '%ROOT_DIR%local.properties' | Select-String '^sdk\.dir=' | Select-Object -First 1).ToString(); $l.Substring(8).Replace($bs+$co,$co).Replace($bs+$bs,$bs)"`) do set "SDK_PATH=%%A"
if defined SDK_PATH goto :SdkResolved

:SdkFromDefault
set "SDK_PATH=%LOCALAPPDATA%\Android\Sdk"

:SdkResolved
if exist "%SDK_PATH%" goto :SdkOk
echo Error: Android SDK not found (resolved: "%SDK_PATH%").
echo   Set ANDROID_SDK_ROOT, or add sdk.dir to local.properties
exit /b 1

:SdkOk
echo Using SDK: %SDK_PATH%

set "NDK_ROOT=%SDK_PATH%\ndk"
if not exist "%NDK_ROOT%" (
    echo Error: no NDK in "%NDK_ROOT%".
    echo   Install it: Android Studio > SDK Manager > SDK Tools > NDK
    exit /b 1
)
set "NDK_VER=27.2.12479018"
if defined TGWS_NDK_VERSION set "NDK_VER=%TGWS_NDK_VERSION%"

echo Using NDK: %NDK_VER%

set "ANDROID_NDK_HOME=%NDK_ROOT%\%NDK_VER%"
set "NDK_HOME=%ANDROID_NDK_HOME%"
set "NDK_BIN=%ANDROID_NDK_HOME%\toolchains\llvm\prebuilt\windows-x86_64\bin"

if not exist "%NDK_BIN%\aarch64-linux-android21-clang.cmd" (
    echo Error: NDK clang wrapper not found at %NDK_BIN%
    exit /b 1
)

where cargo >nul 2>nul
if %errorlevel% neq 0 (
    echo Error: cargo not found in PATH. Install Rust from https://rustup.rs
    exit /b 1
)

set "HOST_TC=stable-x86_64-pc-windows-msvc"
where link.exe >nul 2>nul
if %errorlevel% neq 0 (
    echo Note: MSVC link.exe not found - using the windows-gnu host toolchain.
    echo       If linking still fails, install LLVM-MinGW or MSYS2 and add it to PATH.
    set "HOST_TC=stable-x86_64-pc-windows-gnu"
)
set "RUSTUP_TOOLCHAIN=%HOST_TC%"

echo Using host toolchain: %RUSTUP_TOOLCHAIN%
rustup target add --toolchain %HOST_TC% aarch64-linux-android >nul 2>nul
if errorlevel 1 exit /b 1
if /I not "%~1"=="--arm64-only" (
    rustup target add --toolchain %HOST_TC% armv7-linux-androideabi >nul 2>nul
    if errorlevel 1 exit /b 1
)

set "CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER=%NDK_BIN%\aarch64-linux-android21-clang.cmd"
set "CC_aarch64_linux_android=%NDK_BIN%\aarch64-linux-android21-clang.cmd"
set "AR_aarch64_linux_android=%NDK_BIN%\llvm-ar.exe"

set "CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER=%NDK_BIN%\armv7a-linux-androideabi21-clang.cmd"
set "CC_armv7_linux_androideabi=%NDK_BIN%\armv7a-linux-androideabi21-clang.cmd"
set "AR_armv7_linux_androideabi=%NDK_BIN%\llvm-ar.exe"

set "RUSTFLAGS=--remap-path-prefix=%USERPROFILE%\.cargo=CARGO_HOME"

if not exist "%ROOT_DIR%build\generated\tgwsNative\arm64-v8a"   mkdir "%ROOT_DIR%build\generated\tgwsNative\arm64-v8a"
if not exist "%ROOT_DIR%build\generated\tgwsNative\armeabi-v7a" mkdir "%ROOT_DIR%build\generated\tgwsNative\armeabi-v7a"

cd /d "%ROOT_DIR%"
if errorlevel 1 exit /b 1

set "CARGO_OUTPUT="
for /f "usebackq delims=" %%D in (`powershell -NoProfile -Command "$metadata = cargo metadata --offline --locked --no-deps --format-version 1; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }; ($metadata | ConvertFrom-Json).target_directory"`) do set "CARGO_OUTPUT=%%D"
if not defined CARGO_OUTPUT (
    echo Error: could not resolve Cargo target directory.
    exit /b 1
)

echo.
echo [1/2] arm64-v8a (release, API 21)...
set "TGWS_BASE_RUSTFLAGS=%RUSTFLAGS%"
set "RUSTFLAGS=%TGWS_BASE_RUSTFLAGS% -Clink-arg=-Wl,-z,max-page-size=16384 -Clink-arg=-Wl,-z,common-page-size=16384"
cargo build --release --locked --target aarch64-linux-android
if %errorlevel% neq 0 (
    echo BUILD FAILED for arm64-v8a!
    exit /b 1
)
call :StageLibrary aarch64-linux-android arm64-v8a
if errorlevel 1 exit /b 1
set "RUSTFLAGS=%TGWS_BASE_RUSTFLAGS%"

if /I "%~1"=="--arm64-only" goto :Arm64Only

echo.
echo [2/2] armeabi-v7a (release, API 21)...
cargo build --release --locked --target armv7-linux-androideabi
if %errorlevel% neq 0 (
    echo BUILD FAILED for armeabi-v7a!
    exit /b 1
)
call :StageLibrary armv7-linux-androideabi armeabi-v7a
if errorlevel 1 exit /b 1

for %%F in ("%ROOT_DIR%build\generated\tgwsNative\arm64-v8a\libtgwsproxy.so") do (
    echo arm64-v8a:   OK [%%~zF bytes]
)
for %%F in ("%ROOT_DIR%build\generated\tgwsNative\armeabi-v7a\libtgwsproxy.so") do (
    echo armeabi-v7a: OK [%%~zF bytes]
)

echo.
echo === BUILD SUCCESS ===
echo   arm64-v8a:   build\generated\tgwsNative\arm64-v8a\libtgwsproxy.so
echo   armeabi-v7a: build\generated\tgwsNative\armeabi-v7a\libtgwsproxy.so
echo.
echo Next: gradlew.bat :app:assembleArm64Debug
echo.
exit /b 0

:Arm64Only
echo ARM64 library staged in build\generated\tgwsNative\arm64-v8a
exit /b 0

:StageLibrary
set "TGWS_LIBRARY_SOURCE=%CARGO_OUTPUT%\%~1\release\libtgwsproxy.so"
set "TGWS_LIBRARY_STAGED=%ROOT_DIR%build\generated\tgwsNative\%~2\libtgwsproxy.so"
if not exist "%TGWS_LIBRARY_SOURCE%" (
    echo Error: Cargo output missing for %~2 at "%TGWS_LIBRARY_SOURCE%".
    exit /b 1
)
copy /y "%TGWS_LIBRARY_SOURCE%" "%TGWS_LIBRARY_STAGED%" >nul
if errorlevel 1 exit /b 1
powershell -NoProfile -Command "$ErrorActionPreference = 'Stop'; function HashFile($path) { $sha = [Security.Cryptography.SHA256]::Create(); try { $file = [IO.File]::OpenRead($path); try { [BitConverter]::ToString($sha.ComputeHash($file)).Replace('-', '') } finally { $file.Dispose() } } finally { $sha.Dispose() } }; $source = HashFile $env:TGWS_LIBRARY_SOURCE; $staged = HashFile $env:TGWS_LIBRARY_STAGED; if ($source -ne $staged) { throw 'Staged library SHA-256 mismatch' }; Write-Output ('%~2 SHA-256: ' + $staged)"
exit /b %errorlevel%
