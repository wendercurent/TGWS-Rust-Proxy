---
name: tgws-emulator-testing
description: Operates the permanent local Android Emulator stand (TGWS-Test-Android on drive D:) for repeatable, anonymized A/B/C testing of original TG WS Proxy (amurcanov v1.2.3), stable TGWS Rust Proxy (v1.1.0), current debug candidate, and official Telegram Android without interfering with the owner's physical phone.
---

# TGWS Android Emulator Testing Stand

Use this skill whenever you need repeatable, agent-driven Android installation, UI automation, log capture, and A/B/C proxy comparison on the local laptop Android Emulator (`TGWS-Test-Android`), while keeping results strictly separated from physical-phone testing (`tgws-device-testing`).

## 1. Storage Layout & Scoped Environment (Drive D: Only)

Never install SDK packages, system images, AVDs, snapshots, or temporary downloads onto drive `C:`. All emulator files live under `<emulator-root>`:

- `<emulator-root>\sdk` (`ANDROID_HOME` / `ANDROID_SDK_ROOT`)
- `<emulator-root>\avd` (`ANDROID_AVD_HOME`)
- `<emulator-root>\android-home` (`ANDROID_USER_HOME`)
- `<emulator-root>\jdk` (portable Temurin JDK 17 for `sdkmanager` / `avdmanager`)
- `<emulator-root>\downloads\apks` (verified official APKs with recorded SHA-256)
- `<emulator-root>\temp` (`TEMP` / `TMP`)
- `<emulator-root>\scripts` (`env.ps1`, `start-avd.ps1`, `stop-avd.ps1`, `check-avd.ps1`, `collect-diag.ps1`)
- `<emulator-root>\test-results` (raw anonymized runs; **never commit to Git**)

Always source `<emulator-root>\scripts\env.ps1` (or run scripts via `powershell -ExecutionPolicy Bypass -File ...`) so global Windows SDK/Gradle settings remain untouched.

## 2. AVD Specification & Lifecycle

- **AVD Name**: `TGWS-Test-Android`
- **System Image**: `system-images;android-30;google_apis;x86_64` (Android 11 / API 30 Google APIs x86_64 with built-in Google `libndk_translation.so` supporting `x86_64,x86,arm64-v8a,armeabi-v7a,armeabi`, allowing unmodified official ARM64/ARM32/Universal APKs to run directly without modifying release build configs).
- **Hardware**: 4 vCPUs, 3072 MB RAM, 720×1520 @ 320 dpi, 4096 MB persistent userdata, WHPX hardware acceleration.
- **ADB Serial**: `emulator-5554` (local loopback ADB server only; **never** expose ADB publicly).

### Start / Check / Stop

- **Headless (for automated tests)**:
  ```powershell
  # From agent run_command with IsDaemon=true, or locally via start-avd.ps1:
  powershell -ExecutionPolicy Bypass -File <emulator-root>\scripts\start-avd.ps1 -Headless
  ```
- **Visible GUI (for manual owner Telegram login or visual inspection)**:
  ```powershell
  powershell -ExecutionPolicy Bypass -File <emulator-root>\scripts\start-avd.ps1
  ```
- **Verify boot, ABI bridge, and packages**:
  ```powershell
  powershell -ExecutionPolicy Bypass -File <emulator-root>\scripts\check-avd.ps1
  ```
- **Graceful stop (preserves userdata & snapshot)**:
  ```powershell
  powershell -ExecutionPolicy Bypass -File <emulator-root>\scripts\stop-avd.ps1
  ```

Never recreate or wipe `TGWS-Test-Android` between normal builds so permitted test state is preserved.

## 3. Strict Device & Package Isolation

- **Always pass `-s emulator-5554`** to every local `adb` command. Never assume a single device is connected.
- Physical phone commands run exclusively over SSH to the main PC (`tgws-device-testing`) with explicit owner consent — never mix emulator and physical-phone metrics.
- Installed side-by-side comparison packages (distinct package IDs, zero re-signing):
  - **A (Original upstream)**: `com.amurcanov.tgwsproxy` (`amurcanov/tg-ws-proxy-android` `v1.2.3`, `versionCode=123`)
  - **B (Published stable)**: `dev.wendercurent.tgws` (`wendercurent/TGWS-Rust-Proxy` `v1.1.0`, `versionCode=1251`)
  - **C (Current debug candidate)**: `com.amurcanov.tgwsproxy.rustdev` (exact local build SHA-256)
  - **Telegram client**: `org.telegram.messenger.web` (official standalone APK from `telegram.org/dl/android/apk`)
- **Port safety**: Never run two local proxies on port `1443` simultaneously. Before starting the next app in an A/B/C run, stop the active proxy cleanly and verify port `1443` (`05A3` in `/proc/net/tcp`) is closed (`am force-stop <prev_pkg>`).
- **Zero `adb reverse`**: Never use `adb reverse` to route proxy upstream traffic through a host proxy. (`adb -s emulator-5554 forward tcp:<host_port> tcp:1443` may be used strictly to drive synthetic MTProto test clients into the emulator proxy's local port while upstream traffic exits via the emulator's own network stack.)

## 4. A/B/C Comparison Methodology

1. Alternate test order across runs (e.g. `A -> B -> C-default -> C-ws80 -> C-ws80 -> A`) to neutralize cache warming, DNS caching, and server/network drift.
2. Compare **both**:
   - **Out-of-the-box defaults**: `A` (`amurcanov v1.2.3` release APK defaults to `CloudFlare CDN = ON` with empty Direct DC IPs over TLS/443; note that post-`v1.2.3` `upstream/main` `540e588` sets `DISABLE_SECURE=true` + `NoVerify`) vs `B` (`v1.1.0`) vs `C-default` (DirectWss + CF fallback, strict `webpki_roots` TLS/443, WS/80 OFF).
   - **Matched transport policy**: `A-direct` (`CloudFlare CDN = OFF` Direct DC mode) vs `C-default`, and `C-ws80` (opt-in Wi-Fi WS/80 enabled explicitly in Settings) so architectural differences in pooling, fallback, circuit breakers, timeouts, and DNS are isolated from outer TLS vs WS/80 policy.
3. Run repeated trials (prefer `5` repeats for short cold/warm/burst scenarios; fewer for multi-MB transfers, recording limitations explicitly).
4. Record per scenario: median latency, worst-case latency, success rate, stall/timeout count, `WsPool` hit/miss/stale counts, route/fallback selection, `TOTAL PSS`, `Native Heap`, and CPU usage.
5. Normalize log events across A/B/C formats into common milestones: client init -> DC/role/CDN -> DNS -> TCP -> TLS -> WS 101 -> first MTProto response -> transfer -> close reason. Mark unavailable metrics as `N/A` (never fabricate missing fields).

## 5. Collecting Anonymized Diagnostics

Use `collect-diag.ps1` (automatically redacts `secret=...`, `dd...`, `ee...` tokens):
```powershell
powershell -ExecutionPolicy Bypass -File <emulator-root>\scripts\collect-diag.ps1 -Label "C-cand-run1" -Package "com.amurcanov.tgwsproxy.rustdev" -ScreenCap -UiDump
```

## 6. Telegram Privacy & Account Safety

- Never copy auth keys, session files, or personal data from the owner's physical smartphone to the emulator.
- Never request passwords, SMS/login codes, or secrets in chat; if manual Telegram login is needed, launch the emulator in visible GUI mode for the owner to sign in directly.
- Restrict automated Telegram UI actions strictly to a dedicated test account or neutral files in Saved Messages. Never read or export private chats.
- Never commit raw logcats, screenshots containing personal chats, proxy secrets, phone numbers, or local user paths to Git or `docs/WORKLOG.md`.

## 7. Emulator Limitations & Mandatory Physical Gate

- Emulator networking traverses the host laptop's virtual NAT (`netsim` / SLIRP) and does **not** reproduce carrier LTE radio, CGNAT, carrier DPI, vendor Doze/battery killers, or real Wi-Fi <-> LTE handovers.
- ARM64 binaries run via `libndk_translation.so`, so CPU/PSS overhead is slightly higher than native ARM64 hardware; compare relative A vs B vs C deltas inside the emulator, and validate absolute performance on physical hardware.
- **Never** treat an emulator `PASS` as a substitute for physical Android verification (`tgws-device-testing`) or release readiness (`tgws-release-gate`). Do **not** add emulator-only hacks to production code.
