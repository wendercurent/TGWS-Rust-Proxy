# TGWS Rust Proxy — Agent & Engineering Guidelines

## 1. Project Identity & Architecture
- **Repository**: `wendercurent/TGWS-Rust-Proxy` (GPL-3.0, with MIT protocol attribution to `Flowseal/tg-ws-proxy` and `valnesfjord/tg-ws-proxy-rs`).
- **Stack**: Rust + Tokio native proxy core (`libtgwsproxy.so` via JNA `5.17.0`), Kotlin + Jetpack Compose Android app, Android SDK/NDK (`NDK 27.2.12479018`).
- **ABI & SDK invariants**:
  - Keep `minSdk = 21` across all flavors (`arm64`, `arm32`, `universal`).
  - Keep **both** `arm64-v8a` (16 KiB ELF page alignment: `-Wl,-z,max-page-size=16384 -Wl,-z,common-page-size=16384`) and `armeabi-v7a` working.
  - Native libraries are built via `build_so.bat` into `build/generated/tgwsNative/<abi>/libtgwsproxy.so` with SHA-256 verification and picked up by `app/build.gradle.kts`.
- **Branch isolation**:
  - Active feature/fix work must happen on dedicated branches/worktrees branched from the verified latest working baseline (do not assume remote `main` is newer than local stability branches without checking `git branch -avv` and `git log`).
  - Voice/video calls (`feat/calls`) remain strictly independent; do not develop Telegram calls, add `VpnService` for calls, or merge `feat/calls` into the main proxy line.

## 2. Dual-Machine Development & Build Rules
- **Source editing**: Reading and editing repository files is permitted directly through the shared workspace mount.
- **Main PC**: Source editing, Git, review, and local USB ADB when the handset is attached.
- **Second laptop**: Cargo tests and benchmarks, Android JUnit and APK builds when supported, and external probes on the designated network. Verify the SSH host, toolchain, and commit and map paths before using a shared checkout. An exact-source isolated build copy is also valid.
- **Physical Android**: Use USB ADB for control. Run transport probes and Telegram through the handset's actual active Wi-Fi or cellular network. Record the executor, SHA and network for each result.
  - If the test laptop is unavailable, record that test as BLOCKED. Local fixtures or builds can continue with their actual provenance.
  - Do not reinstall existing toolchains or run parallel Cargo or Gradle builds in the same worktree.
- **Windows non-ASCII profile path workaround**:
  - On Windows build hosts whose user profile directory contains non-ASCII characters, MinGW `ld.exe` response files and Java forked Gradle test workers fail if caches reside under `%USERPROFILE%`.
  - Always point `CARGO_HOME`, `RUSTUP_HOME`, `CARGO_TARGET_DIR`, `GRADLE_USER_HOME`, and `ANDROID_HOME` / `ANDROID_SDK_ROOT` to ASCII-only paths on the build host when running `cargo`, `build_so.bat`, or `gradlew.bat`.
- **ADB on multi-user / dual-app Android devices**:
  - Pass `--user 0` to `adb shell pm ...`, `adb install --user 0 -r ...`, and `adb shell am start --user 0 ...` to avoid `SecurityException` on secondary dual-app user profiles.
  - Never modify, downgrade, uninstall, or clear data of the owner's installed Telegram client or production proxy (`dev.wendercurent.tgws`) without explicit permission.
  - Install and test debug builds side-by-side under the `.rustdev` debug applicationId suffix (`com.amurcanov.tgwsproxy.rustdev`) on a non-conflicting local port.

## 3. Hard Safety, Security & Transport Invariants
- **Git safety**:
  - Never run `git reset --hard`, `git clean -fd`, force-push, delete/overwrite uncommitted changes, auto-merge into `main`, publish releases, or change repository visibility.
  - Make clean, atomic local commits per verified independent fix.
- **App identity & UI**:
  - Never change production `applicationId` (`dev.wendercurent.tgws`), signing configuration, branding, or user-facing UI without clear technical necessity.
- **Transport security**:
  - **Never** disable TLS certificate chain or hostname verification (`webpki_roots::TLS_SERVER_ROOTS` must remain enforced on all TLS routes: `DirectWss`, `CfWss`, `WorkerWss`, `CfH2Media`).
  - Plaintext WS/80 (`CFPROXY_PLAIN_WS80`, `CF_WS80_WIFI`) must remain **OFF by default** and strictly opt-in; never apply it to `DirectWss` or `CfH2Media`.
  - Experimental HTTP/2 media (`CfH2Media`) must remain **OFF by default** until stability is proven.
  - Preserve existing working routes, manual routing order when automatic sticky routing is disabled, per-`(epoch, DC, role, test)` state isolation, and automatic failover on confirmed failures.
- **Secrets & privacy**:
  - Never commit `local.properties`, keystores, signing passwords, MTProto secrets, tokens, private hostnames/IPs, local OS usernames/profile paths, or device serial numbers to Git, logs, `AGENTS.md`, or `docs/WORKLOG.md`.

## 4. Verification & Reporting Standards
- Every change must address a concrete defect, risk, or measurable problem and include targeted regression tests.
- Strictly distinguish verification outcomes: `PASS`, `FAIL`, `NOT TESTED`, `BLOCKED`.
- An open TCP port, TLS handshake, HTTP `101`, or even a single `resPQ` frame is **not** full proof of Telegram usability; never claim untested flows succeeded.
- Large file download or loopback proxy tests do **not** replace live in-app standalone Telegram self-update UI verification if the connected handset cannot run that exact scenario.
- Track progress concisely in `docs/WORKLOG.md` after each verified stage.

## 5. Agent Skills
- Read `tgws-workspace-safety` before edits, builds or tests. For known fixes use `systematic-debugging`, `test-driven-development` and `tgws-regression-audit`. Use `tgws-network-testing` for transports, `tgws-emulator-testing` for repeatable local AVD A/B/C runs, and `tgws-device-testing` for physical handset checks.
- Review each fix with `requesting-code-review` and check fresh evidence with `verification-before-completion`. Use `tgws-release-gate` before any merge or release readiness claim.
- Project skills live under `.agents/skills`. If absent from the current catalog, read their `SKILL.md` files directly. See [skill provenance](docs/AGENT-SKILLS.md).
