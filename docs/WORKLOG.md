# TGWS Rust Proxy — Worklog

## Stage 1: Fix Telegram Standalone Self-Update (`fix/telegram-app-update`)

- **Baseline branch / SHA**: `fix/proxy-stability` @ `16f3ad3771f3642fa25c100e97e5f467cfb9053a` (`v1.1.0`, `versionCode = 1251`, 54 commits ahead of `origin/main` `a6f66f46e4a59a10a0a2eea162c4289af612bd80`).
- **Working branch**: `fix/telegram-app-update` (isolated Git worktree; `fix/proxy-stability`, `feat/midnight-flight-ui`, and `feat/calls` untouched).
- **Control build before edits**:
  - `build_so.bat --arm64-only`: `PASS` (verified SHA-256 staging).
  - `gradlew.bat :app:assembleArm64Debug --no-daemon`: `PASS`.

### Root Causes Fixed & Commits
1. **`e83ec3a`** — `docs: add AGENTS.md dual-PC workflow and safety invariants`
   - Added persistent workflow, build, security, privacy, and verification rules in `AGENTS.md`.
2. **`94326c9`** — `fix(proxy): stop hijacking unconfigured CDN DC 203 to DC 2`
   - *Files*: `src/proxy.rs`, `src/balancer.rs`.
   - *Root cause*: Standalone Telegram downloads self-update APKs (`pendingAppUpdate.document` via `FileLoader` / `FileLoadOperation`) over MTProto and frequently receives `upload.fileCdnRedirect` to Telegram CDN **DC 203** (`91.105.192.100`, `isCdnDatacenter = true`). `select_direct_target` hardcoded `DcKey(203, false, false) -> 149.154.167.220` (`kws2.web.telegram.org`, DC 2), causing DC 2 to return master RSA fingerprints rejected by `Telegram-Android`'s `Handshake.cpp` while our router sticky-pinned `DirectWss` for 15 minutes and starved `CfWss` (`kws203.<cf-domain>`) and `WorkerWss` (`?dst=91.105.192.100&dc=203`).
   - *Fix*: Removed the hardcoded DC 203 direct hijack (explicit `203:<ip>` / `-203:<ip>` overrides continue working), pinned verified working CF base domains in `BALANCER` on `ProtocolResponse`, pre-seeded negative media DCs (`-1..-5, -203`), and added `parse_res_pq_fingerprints` / `reply_is_res_pq_padded` for `0xDDDDDDDD` Padded Intermediate frames (keeping `reply_is_res_pq` strict for unpadded `0xEEEEEEEE`).
3. **`59c4d5b`** — `fix(cfproxy): use base domain TLS SNI with kws Host and strict cert verification`
   - *Files*: `src/cfproxy.rs`, `src/ws.rs`, `src/proxy.rs`.
   - *Root cause*: `cf_connect_domain` sent `SNI = kws{dc}.<base-domain>`, triggering TLS timeouts on networks filtering `kws*` in ClientHello SNI.
   - *Fix*: Added `cf_sni_for_host` and `ws_connect_once_with_sni` so `CfWss` sends `<base-domain>` as TLS SNI while keeping `kws{dc}.<base-domain>` for DNS resolution and the HTTP `Host` header, with strict `rustls` + `webpki_roots` CA and hostname verification intact. `DirectWss`, `WorkerWss`, and `CfH2Media` remain unchanged.
4. **`10a37d0`** — `fix(proxy): support 8-stream parallel downloads and tolerate local client backpressure`
   - *Files*: `src/config.rs`, `src/dial.rs`, `src/cfproxy.rs`, `src/ws.rs`, `src/routing.rs`, `src/proxy.rs`.
   - *Root cause*: `FileLoadOperation` opens up to 8 concurrent download streams and pauses reading sibling local sockets while reordering chunks. Local client writes timed out after 5s (`WS_WRITE_TIMEOUT -> client_backpressure`), while 0ms single-flight `try_cf_domain(base_domain)`, `CFPROXY_GLOBAL_PARALLEL = 4`, host dial limit `3`, `dial::TOTAL = 10`, and `in_flight` cap `4` dropped parallel streams with `busy` / `family_budget`. `WsPool::warmup` also skipped media slots (`-2`, `-4`).
   - *Fix*: Introduced `CLIENT_WRITE_TIMEOUT = 60s` for local loopback client writes (cancellation/handover still abort immediately), raised bounded concurrency limits (`CFPROXY_GLOBAL_PARALLEL = 12`, `dial::TOTAL = 16`, `acquire_cf_domain(base_domain, 8)`, per-host limit `8`, healthy-route `FAMILY_HEALTHY_MAX_IN_FLIGHT = 8` while preserving `FAMILY_THRESHOLD = 4` for unproven routes), enabled 2-pass busy retry, and warmed both main and media `WsPool` slots.
5. **`a8c972b`** — `fix(android): add standalone Telegram package visibility`
   - *Files*: `app/src/main/AndroidManifest.xml`, `app/src/main/java/com/amurcanov/tgwsproxy/ui/ConnectionTab.kt`, `app/src/test/java/com/amurcanov/tgwsproxy/TelegramPackageVisibilityTest.kt`.
   - *Fix*: Added `org.telegram.messenger.web` (official standalone APK package) and `org.telegram.messenger.beta` to `<queries>` and `telegramPackages`, covered by JUnit manifest-sync tests.
6. **`ccff0d2`** — `test(proxy): use async LOOPBACK_TEST_LOCK across await points`
   - *Files*: `src/ws.rs`, `src/proxy.rs`.
   - *Fix*: Serialized loopback TLS fixture tests with `tokio::sync::Mutex` so `cargo clippy --all-targets` reports zero warnings in added/modified code and tests remain safe under multi-threaded execution.

### Upstream & Reference Sources Consulted
- `Flowseal/tg-ws-proxy` (`v1.12.0` / `9f71904`): `proxy/config.py`, `proxy/pool.py`, `proxy/bridge.py`.
- `valnesfjord/tg-ws-proxy-rs` (`53f3922`): `src/config.rs`, `src/ws_client.rs`.
- `malordin/tg-ws-proxy-android` (`a98fd27c384452b8b0e78a4273abf005077aad6b`) & `Regstar2/tg-ws-proxy-android` (`35e8a8c`, Issue #156 / PR #157).
- `TelegramMessenger/Telegram-Android`: `FileRefController.java`, `SharedConfig.java`, `FileLoader.java`, `FileLoadOperation.java`, `Connection.cpp`, `Handshake.cpp`, `Datacenter.cpp`.

### Verification Results
- **Rust unit & integration suite** (`cargo test --locked --offline --lib -- --test-threads=1`): **`PASS`** (`130 passed; 0 failed; 12 ignored`, including `unconfigured_dc203_routes_via_cdn_fallbacks_without_hijacking_to_dc2`, `parse_res_pq_fingerprints_handles_padded_and_unpadded_frames`, `cf_sni_for_host_splits_kws_subdomains_and_leaves_other_hosts_none`, `cf_sni_split_sends_base_domain_sni_verifies_cert_and_preserves_kws_http_host`, `client_backpressure_over_6s_completes_chunked_download_without_abort`, and `eight_parallel_cdn_dc203_download_streams_succeed_on_single_cf_domain`).
- **Rust clippy** (`cargo clippy --locked --offline --all-targets`): **`PASS`** (0 warnings in added/modified code; 25 pre-existing warnings in untouched lines).
- **Live Cloudflare base-SNI WSS probe** (`cloudflare_dc2_and_dc203_sni_split_probe -- --ignored`): **`PASS`** (TLSv1.3 verified on 2 default CF domains; HTTP 101 `binary`; validated `resPQ` in 256–362 ms; DC 2 returned 3 master RSA fingerprints distinct from CDN DC 203's 2 CDN RSA fingerprints).
- **Android JVM unit suite** (`gradlew.bat :app:testArm64DebugUnitTest --no-daemon`): **`PASS`** (`BUILD SUCCESSFUL`, including `TelegramPackageVisibilityTest`).
- **Dual-ABI native `.so` build** (`build_so.bat`): **`PASS`** (`arm64-v8a` 16 KiB aligned `2,567,208` bytes + `armeabi-v7a` API 21 `1,718,092` bytes, SHA-256 verified).
- **Debug APK assembly** (`:app:assembleArm64Debug :app:assembleArm32Debug :app:assembleUniversalDebug`): **`PASS`** (`BUILD SUCCESSFUL`).
- **Side-by-side Android 13 ARM64 device smoke** (`com.amurcanov.tgwsproxy.rustdev`, `--user 0`): **`PASS`** (installed and launched cleanly, native `.so` mapped, zero `AndroidRuntime` crashes; production `dev.wendercurent.tgws` untouched).
- **Live in-app self-update UI inside standalone `org.telegram.messenger.web`**: **`BLOCKED` / `NOT TESTED`** (test handset currently has Google Play `org.telegram.messenger` `13.4.2` installed; owner's Telegram installation is not modified or reinstalled without permission).

### Open Issues & Next Step
- **Open**: Field verification of standalone `org.telegram.messenger.web` in-app APK self-update UI requires a device with an older standalone `org.telegram.messenger.web` build (with owner approval).
- **Next stage**: P0 mobile LTE stability, route retention, DNS recovery, and diagnostics freshness audit on top of `fix/telegram-app-update` (or next dedicated branch after review).

---

## Stage 2: P0 Mobile LTE Stability, Adaptive Routing & Handover Recovery (`fix/lte-route-stability`)

- **Baseline branch / SHA**: `fix/telegram-app-update` @ `b4d8eec` (preserved intact; `main`, `fix/proxy-stability`, `feat/calls` untouched).
- **Working branch**: `fix/lte-route-stability` (isolated Git worktree; production app untouched).
- **Invariants preserved**: `minSdk = 21`, dual-ABI `arm64-v8a` (16 KiB) + `armeabi-v7a`, strict `rustls` + `webpki_roots` TLS verification, opt-in-only WS/80, experimental H2 off by default, no process-wide `bindProcessToNetwork`.

### Root Causes Fixed & Atomic Commits
1. **`b4cddd0`** — `fix(proxy): guard ProtocolResponse against InvalidEnvelope and cap client write timeout at 30s`
   - *Files*: `src/config.rs`, `src/proxy.rs`.
   - *Root cause*: `bridge_ws_detailed` and `bridge_tcp_observed` could promote a route to `ProtocolResponse` / `Sustained` (and pin `BALANCER`) even after observing `ReplyClass::InvalidEnvelope`; `CLIENT_WRITE_TIMEOUT = 60s` left stalled local client tasks holding session slots (out of 64) for too long.
   - *Fix*: Tracked `invalid_envelope = true` on `ReplyClass::InvalidEnvelope` and gated `ProtocolResponse` / `Sustained` on `!invalid_envelope`; capped `CLIENT_WRITE_TIMEOUT` at `30s` (6x headroom over legacy `5s`, 2x faster stuck-slot release). Added regression tests for unknown/additional DCs (`7`, `15`, `203`, `205`, `10002`, `-203`) and strict rejection of transport errors, quick ACKs, partial frames, and `InvalidEnvelope`.
2. **`da6548e`** — `fix(dns): fence DoH client per epoch, invalidate failed cached IP, add AAAA fallback`
   - *Files*: `src/cfproxy.rs`.
   - *Root cause*: Process-lifetime `DOH_CLIENT` kept stale Wi-Fi keep-alive sockets across Wi-Fi↔LTE handovers; `resolve_doh_classified` did not cancel in-flight DoH queries on network epoch change; cached CF IPs remained pinned up to `300s` even after immediate `Tcp`/`Tls`/`Timeout`/`Io` dial failures; DoH queried only `type=A`, failing on IPv6-only / NAT64 mobile networks when no A record was returned.
   - *Fix*: Replaced global `DOH_CLIENT` with epoch-fenced `DOH_CLIENT_BY_EPOCH` (rotated on epoch change and `clear_dns_state`/`prune_dns_state`), raced `trace::network_changed(epoch)` during DoH resolution, added `DnsRecoveryState::invalidate_cached_ip` on failed cached/DoH dials (`0s` stale IP retention vs `300s`), and added `type=AAAA` (RR 28) fallback when `type=A` yields `NoPublicIp`.
3. **`32741d4`** — `fix(routing): accelerate cross-DC DirectWss degradation on LTE and tighten TCP keepalive`
   - *Files*: `src/routing.rs`, `src/ws.rs`, `src/proxy.rs`.
   - *Root cause*: On cellular networks where `DirectWss` (`149.154.167.220:443`) is blocked/throttled, every DC/role (`2`, `-2`, `4`, `-4`, `203`) had to fail independently before shifting traffic to proven `CfWss` / `WorkerWss`; default TCP keepalive probes (~11m45s) delayed detection of silently dropped mobile NAT connections.
   - *Fix*: Enabled cross-DC `direct_is_degraded` promotion on cellular after `failures_before_cooldown` (2+) current-epoch `DirectWss` failures with 0 healthy `DirectWss` routes (promoting proven healthy `CfWss` and `WorkerWss` ahead of degraded `DirectWss`, saving ~10–15s on cold LTE switches); applied `apply_tcp_keepalive` (`20s` idle + `5s` probe interval) to both WSS and raw TCP fallback sockets.
4. **`da08549`** — `fix(android): normalize LinkProperties and dispatch onLost/onAvailable immediately`
   - *Files*: `app/src/main/java/com/amurcanov/tgwsproxy/NetworkSnapshotPolicy.kt`, `app/src/main/java/com/amurcanov/tgwsproxy/ProxyService.kt`, `app/src/test/java/com/amurcanov/tgwsproxy/NetworkSnapshotPolicyTest.kt`.
   - *Root cause*: Raw `LinkProperties` strings included link-local `fe80:`/`169.254.` addresses, interface flags, and unsorted DNS lists, causing benign LTE SLAAC/DNS-order jitter to emit false epoch bumps that wiped Rust route health and DNS caches; `onLost`/`onAvailable` waited behind the `250ms` debounce timer, delaying handover teardown.
   - *Fix*: Added `normalizeLinks` (strips link-local addresses and flag suffixes, deduplicates and sorts addresses + DNS), dispatched `onLost` and `onAvailable` immediately via `scheduleImmediateNetworkSnapshot()`, and re-synced snapshot state on `startProxy` success.
5. **`097dd37`** — `test(proxy): add 1-16 parallel load benchmark and Wi-Fi/LTE handover recovery test`
   - *Files*: `src/proxy.rs`.
   - *Fix*: Added loopback load benchmark across `1, 2, 4, 8, 16` concurrent clients (DCs `1, 2, -2, 4, -4, 203`, 128 KiB verified payload each) and Wi-Fi → LTE → Wi-Fi handover + abrupt upstream drop fault-injection test.
6. **`52d1078`** — `fix(ws): remove socket2 all-feature-gated with_retries for Android ABI build`
   - *Files*: `src/ws.rs`.
   - *Fix*: Removed `TcpKeepalive::with_retries(3)` (requires `socket2` feature `all` on Android targets) while preserving `with_time(20s)` + `with_interval(5s)` (~65s dead-peer detection vs ~11m45s OS default) without altering `Cargo.toml`/`Cargo.lock`.

### Before / After Measurements
- **Stale cached CF IP retention after dial failure**: `300 s` -> `0 s` (immediate invalidation).
- **Android `onLost` / `onAvailable` handover dispatch delay**: `250 ms` debounce -> `0 ms` immediate dispatch; simulated Wi-Fi → LTE teardown `0 ms`, LTE → Wi-Fi recovery `1 ms`, `0` leaked pooled sockets.
- **Cold LTE cross-DC `DirectWss` stall before CF/Worker promotion**: independent per-DC timeouts (~10–15s extra across DCs `2/-2/4/-4`) -> 2 cross-DC failures trigger immediate promotion of healthy `CfWss` / `WorkerWss`.
- **TCP silent dead-peer detection (Android/Linux)**: `~11m45s` (30s + 9×75s) -> `~65s` (20s + 9×5s).
- **Local hung-client slot hold cap**: `60 s` -> `30 s` (`CLIENT_WRITE_TIMEOUT`).
- **Loopback parallel load (`1, 2, 4, 8, 16` clients, 128 KiB/client, 0 errors, 0 leaks)**:
  - `1`: TTFB p50/max `56/56 ms`, `1.50 MiB/s`
  - `2`: TTFB p50/max `92/92 ms`, `1.75 MiB/s`
  - `4`: TTFB p50/max `141/141 ms`, `2.06 MiB/s`
  - `8`: TTFB p50/max `258/258 ms`, `2.18 MiB/s`
  - `16`: TTFB p50/max `667/667 ms`, `2.30 MiB/s`
- **Live host Cloudflare base-SNI WSS/443 probe** (`cloudflare_dc2_and_dc203_sni_split_probe`): **`PASS`** in `1.32 s` (`ws_established` `251–285 ms`, TLSv1.3 verified, distinct `resPQ` RSA fingerprints for DC 2 vs CDN DC 203).

### Verification Results
- **Rust unit & integration suite** (`cargo test --locked --offline --lib -- --test-threads=1`): **`PASS`** (`137 passed; 0 failed; 12 ignored`).
- **Rust clippy** (`cargo clippy --locked --offline --all-targets`): **`PASS`** (0 warnings in added/modified code).
- **Android JVM unit suite** (`gradlew.bat :app:testArm64DebugUnitTest --no-daemon`): **`PASS`** (`BUILD SUCCESSFUL`, including `NetworkSnapshotPolicyTest` and `TelegramPackageVisibilityTest`).
- **Dual-ABI native `.so` build** (`build_so.bat`): **`PASS`** (`arm64-v8a` 16 KiB aligned `2,568,656` bytes, SHA-256 `3B9E3E3A163ACFC9B0D623FE0B773B6CCF107A1F03BF5158C102BC23236C53DA`; `armeabi-v7a` API 21 `1,719,292` bytes, SHA-256 `D00BE37E830DAD470A942A468BF2D3B58B7A3C525709D56F3A9C32FF5B4EFEFC`).
- **Debug APK assembly** (`:app:assembleArm64Debug :app:assembleArm32Debug :app:assembleUniversalDebug`): **`PASS`** (`BUILD SUCCESSFUL`):
  - `app/build/outputs/apk/arm64/debug/app-arm64-debug.apk` (`19,438,810` bytes)
  - `app/build/outputs/apk/arm32/debug/app-arm32-debug.apk` (`19,091,919` bytes)
  - `app/build/outputs/apk/universal/debug/app-universal-debug.apk` (`20,594,476` bytes)
- **Side-by-side Android 13 ARM64 device smoke** (`com.amurcanov.tgwsproxy.rustdev`, `--user 0`, Wi-Fi active): **`PASS`** (clean streamed install, cold launch `2188 ms`, alive PID, zero `AndroidRuntime:E` crashes; production `dev.wendercurent.tgws` untouched).
- **Real mobile LTE / cellular network field testing**: **`NOT TESTED / BLOCKED`** (connected handset is currently on Wi-Fi with `Cellular active networks: {}`; device radio settings are not toggled without owner permission).
- **Standalone Telegram `org.telegram.messenger.web` in-app self-update**: **`NOT TESTED / BLOCKED`** (Google Play `org.telegram.messenger` installed on handset; not altered without owner permission).

### Remaining Limitations & Recommended Next Stage
- Real-world LTE/5G cellular validation (Direct WSS vs CF base-SNI WSS/443 vs opt-in WS/80, live Wi-Fi↔LTE handover, and multi-minute idle keepalive survival) requires manual LTE switch on the handset by the owner.
- Recommended next stage: P1 real-device LTE field verification & route telemetry diagnostics (plus optional standalone `org.telegram.messenger.web` self-update field test) before any release merge candidate.

## Android verified stability — control setup (2026-12-05)

- Isolated `fix/android-verified-stability` from `7a886ff`. The existing worktrees and release remain independent.
- Five TGWS skills discovered from the parent workspace, matched to the provided ZIP, and validated with the bundled skill-creator. The fix tree contains the project copies. See [Agent Skills](AGENT-SKILLS.md).
- The installed Android 13 ARM64 debug APK matched the audited `7a886ff` manifest, resources, DEX and ARM64 library. Read-only ADB confirmed a physical handset and no reverse tunnels. The standalone Telegram package was absent. Its in-app update is BLOCKED.
- The configured SSH laptop did not answer the initial connection. Laptop probes and tests remain BLOCKED until SSH connectivity and the toolchain are verified. Windows fixture tests are logged as main-PC local results.

### R9 — padded reference response

- Main PC, Windows USB workstation, localhost fixture. A complete padded `resPQ` with a matching nonce reproduced the reference helper failure (`Invalid`) in one deterministic run. The same test passed after switching the helper to the existing padded validator. This change only affects test code.

### R7 — Cloudflare TLS fallback

- Baseline `7a886ff`, physical Android 13 using its own validated Wi-Fi and Cellular routes, controlled by USB ADB with no reverse tunnels. Two CF domains, DC 2 and 203, three pairs per domain/DC, fixed IP inside each pair, full HTTP Host and strict TLS. Wi-Fi: base 0/12, full 0/12. Cellular: base 0/12, full 0/12. All attempts ended at TLS timeout. The default network handle stayed constant within each run. Laptop SSH reached TCP but never produced a banner; target-network laptop probe BLOCKED.
- Red/green on main-PC localhost fixture. Base TLS timeout now permits one same-peer full-name TLS retry, capped at two seconds including reconnect, with original Host/path, certificate enforcement and captured-epoch cancellation. Original protocol-layer timeouts remain. Explicit certificate rejection did not open a second socket. No change to plaintext opt-in. The scoped Windows Rust suite was 138 PASS, 12 ignored.
- Independent read-only review identified a stale epoch capture and a broader deadline changing error classification. Both were corrected before build. The ARM64 build was made from an isolated copy of `5be9c08` plus precisely the two R7 source changes; both files matched the reviewed worktree. Windows Android JUnit 39 PASS. ARM64 APK SHA-256 `55a65b5a69e0b0e8b0870590a7786f3c3063353c92b38e74bd39604686e51c72`; embedded native SHA-256 `5172756690ee14c7d1f38f6a5fd289da2db3af2238292e19bb091e741f418f07`. Verified debug package, alignment and existing debug signer.
- The owner authorized updating the debug package. Installation preserved its data, APK pulled from the handset matched SHA-256, and cold debug launcher succeeded on Android 13. The service was stopped after package replacement, which is why the repeat instruction includes starting it. Actual Telegram success counts before/after are pending owner observations. R7 is a code/fixture PASS and Android install PASS, with functional impact NOT TESTED.

### R1 — isolate Direct WSS promotion

- Local deterministic red/green reproduced unrelated media reordering from other DC failures. Candidate ranking now requires fresh, phase-specific network dial failures in Cellular and the exact route with its dial target. Every active Direct candidate must be cooling, and the fallback must be proved for the exact scope. After cooldown the Direct route gets its configured position again. Manual order retains precedence. The Wi-Fi opt-in path ignores TLS history belonging to removed candidates.
- Windows localhost Rust suite: 138 PASS, 12 ignored. Android JUnit: 39 PASS. Isolated ARM64 debug APK for this change: SHA-256 `40f695f1b371cd336d32fe56ecb124f030ecbd633cb5e656b346f4f333c51088`, embedded native `63ca548b29f981959f6e4d1b796cd46c4e932a34a6f708919d1e4f2ff36ac15f`. Debug identity, embedded payload and alignment checked. R1 is not installed yet while the owner is comparing the R7 build; Android R1 functional result NOT TESTED.
- R2 audit correction: the source at `7a886ff` does enqueue both `FamilyBudget` and `WsError::Busy` for the same two bounded retry passes. The remaining contention problem is fair admission under shared quotas, including taking a global permit while waiting on a busy domain.

### R2 — bounded Cloudflare admission

- Main-PC Windows localhost red/green: with seven media dials holding the same domain, the eighth must wait and an interactive dial can acquire the available slot. Cloudflare admission reserves one slot per domain and one globally for interactive work. Domain waiting does not take a shared attempt permit. Admission stays within 750 ms and uses the existing epoch-cancelled retry loop.
- The 1/2/4/8/16-client local waves completed. The existing rate-limit fixture also passed its HTTP 429 and 15-second `Retry-After` check. These are controlled fixtures with a simulated cellular epoch.
- Exact ARM64 debug build from `956003b` plus the R2 patch. Windows Android JVM: 39 PASS. APK SHA-256 `d3728e0f448e5253f5399abe33d2eca7e0915c4a54896ad571046d01d7453736`, embedded native `d03c40ed03d850385f894c568584ab43355fbebe367c85192d59107eac0c2c6a`. Debug signer, ABI, embedded payload and alignment verified. Physical Android R2 and laptop target-network tests remain pending.

### R3/R4 — DoH generation and address retry

- Main-PC Windows controlled regressions reproduced rollback of the newer DoH pool and deletion of a replacement cached IP by a late failure. The DoH client retains a monotonic generation watermark, the attempt uses a captured epoch through DNS and dial, and invalidation compares the exact IP. After TCP failure of a resolved cached/DoH address, one bounded alternate excludes that IP, including its IPv4-mapped representation, and can use AAAA. The alternate is cached on successful upgrade. The system dial retains its existing bounded multi-address behavior.
- Windows localhost Rust 141 PASS, 12 ignored, and Android JVM 39 PASS from the isolated R2 plus R3/R4 sources. ARM64 APK SHA-256 `5c1ee0d43b0931ec0f018446726f087f58d4b129485cb8df12a0f4a39322a6a8`, native `1d4099de391a21a5fea56a118e90b4599253e1cf3a2bc2fb8ecd9b0e6900a7f5`. Debug signer, embedded payload and alignment verified.
- Physical IPv6/NAT64 and DoH socket turnover are NOT TESTED. An exhausted system-resolved address set still follows the existing error path, and the DoH cache does not keep a multi-address history across sessions. The implementation addresses the confirmed cache races and a bounded alternate, with broader R4 validation PARTIAL.

### R5 — revoke invalid route evidence

- Main-PC Windows localhost: a late malformed WS frame reproduced early evidence remaining published in a two-read fixture. WS and TCP now publish `InvalidEnvelope` once and avoid a duplicate terminal failure. The route manager revokes confirmed response, byte-threshold evidence, preference and any exact persisted Direct hint. A queued background write cannot restore the revoked hint. The CF Balancer still distributes configured domains by signed DC, and only the epoch-scoped route manager learns preferences from traffic.
- Isolated Windows Rust suite 144 PASS, 12 ignored. Windows Android JVM 39 PASS. ARM64 APK SHA-256 `63b2ea99148962617b746b5cd57654e367daada1b0b679776656b05b7012ca56`, native `7fdd4d2b7c7ffe76730eb1df7ec1a96fa08e383e9b68f16c356699055bfa0689`. Debug signer, alignment and payload verified. Android functional comparison remains NOT TESTED. The delivered 32 KiB threshold remains a volume observation.

### R6 — observe Android default-network transitions

- Immediate default-network updates and debounced property changes use separate jobs. A queued callback for a short-lived default advances the epoch using the actual latest default. On API 21–23 the service listens for legacy default switches and network property callbacks. API 23 reports the active handle. API 21–22 associates a unique matching connected network when possible and falls back to a type-only observation if ambiguous. Sockets use the OS default path and no process binding was added.
- Main-PC Windows Android JVM: 41 PASS with legacy loss/replacement and short-lived-default policy regressions. Exact isolated ARM64 APK SHA-256 `3e633ab80af7388bc7b45bad1ab0590b6df42f303ecece0d1992c83d79910d8b`, native `7fdd4d2b7c7ffe76730eb1df7ec1a96fa08e383e9b68f16c356699055bfa0689`. Debug signer, alignment and embedded payload verified. API 21–23 callbacks, socket path under handover and Android instrumentation are NOT TESTED on hardware.

### R8 — measure complete records and fixture resources

- Main-PC Windows localhost with a simulated cellular epoch, one wave each at 1, 2, 4, 8 and 16 clients. All 31 clients delivered their exact 128 KiB payload. TTFB times the first byte from client init and first-record latency times a complete decrypted 32 KiB record whose content matches the fixture. The 16-client wave measured 803 ms median TTFB, 808 ms median complete record and 1.91 MiB/s aggregate.
- The fixture accepted 31 upstream sockets and joined 31 upstream peer tasks, with all client relay tasks awaited. This scope covers fixture resources. Whole-process sockets and background tasks, extended sessions and mobile performance require separate measurements.

### R7 follow-up — full hostname certificate

- A main-PC localhost regression reproduced failure with a trusted test certificate valid for the full host alone. The dial now permits the same single bounded full-name retry on a Rustls hostname mismatch as on a TLS timeout. The second connection uses the same trusted roots, peer, HTTP Host and path. The fixture checks base-name success, timeout fallback, full-name-only certificate success and refusal of an untrusted certificate without a retry. Candidate Rust suite 144 PASS, 12 ignored.
- Same localhost fixture applied to `7a886ff` in a separate test-only snapshot and to the candidate. One 16-client wave each transferred the exact payload for 16/16 clients. Baseline/candidate median first complete record 935/745 ms, aggregate 1.67/2.09 MiB/s. Concurrent build load and single samples limit the timing comparison. Both fixture runs accepted and joined 31 peers across all waves. The Direct WSS cold/warm matrix also passed locally for pool sizes 0, 1 and 4, with a five-second idle interval.
- The owner completed the earlier `261e3dd` comparison on the handset and noticed no material difference from `7a886ff`. Per-network message and file outcomes and timings were not supplied, so the comparison is PARTIAL. The follow-up source has a separate debug candidate.

### Integrated candidate `4defa83` (2026-12-06)

- Main-PC Windows tests: Rust 144 PASS, 12 ignored, Android JVM 41 PASS. Rust Clippy returned success with 16 warnings. Tested sources matched the candidate index across Rust, Android, and build inputs.
- Debug APK SHA-256: ARM64 `af6f49384316b4d037c0631fcf62e5bc90c22fafdc4ccff11f6b6f27cfca68f8`, ARM32 `31d2b356678d1a7ef936e3d76486dc33e698b0a044222f404fd131b591abd57c`, Universal `a0bb03847a485d8b47e028000a59a9cd6d80ab96d643999eb2a4607a2196d974`. Verified debug signer, ZIP alignment, `minSdk=21` and `versionCode=1251`. Embedded native SHA-256: ARM64 `d6f791f2145079deb2a31dd76137d345fb12bc2d38b70529b1429c2f964b8e2c`, ARM32 `984000770db11923c47d0d3f0477492b0afbe1711b89349e5505d1e90e688056`. ARM64 ELF load segments have 16 KiB alignment. ARM32 and 16 KiB runtime remain NOT TESTED.
- Physical Android 13, validated Wi-Fi and no USB reverse tunnels: debug replacement preserved package data, pulled APK matched the ARM64 hash, cold launcher took 2,169 ms, and the debug service reached foreground. Eight short read-only samples saw both routed transport responses and exhausted attempts. This was an install and service smoke PASS. The exact message/file scenario and switch to LTE have separate evidence requirements.
- Android Lint FAIL on the candidate (36 errors, 115 warnings) and on `7a886ff` (36 errors, 105 warnings). The 36 error entries match exactly after removing build-root paths. They include pre-existing NewApi and InvalidVectorPath findings. The public product `main` was `575f56c`, with `a6f66f4` as its common ancestor with `4defa83`. The local `main` shares no ancestor with the public history. The remote object lookup did not change refs.
- Physical Android 13, Wi-Fi, exact `4defa83`: owner reported Telegram sends succeeded. With manually enabled Wi-Fi WS/80, one fresh photo initially stalled and downloaded within approximately one minute. Later feed photos and videos loaded. This is a PARTIAL cold/warm functional result. Exact counts by media type, LTE, upload/download hashes, sustained transfers, background and battery acceptance remain unverified.
- Separate debug transport observations: one DC 203 session pinned a CF route in 15,263 ms after two full-SNI retries, with zero downstream bytes before client EOF. A later DC 203 session pinned in 126 ms and delivered 4,004,368 bytes. A media DC −2 Direct WSS session ended in upstream EOF after delivering 4,992,926 bytes. These are distinct sessions and do not identify the transport of a particular media item or prove file completion. One Wi-Fi memory sample had PSS 167,540 KiB without a matched baseline.
- Second-laptop SSH remained BLOCKED. Attempts stopped at the SSH banner and the last attempt timed out opening port 22. The handset still lacks an eligible standalone Telegram for the in-app update test, which remains BLOCKED.

### R7 field follow-up — avoid repeated full-name TLS timeouts

- A main-PC loopback regression showed the same unresponsive peer got a fourth socket across two calls, since both calls retried SNI. When both handshakes time out, suppress an additional full-name dial for the exact host, peer and network epoch for 15 seconds. Base TLS and the separately verified retry for a hostname mismatch remain available. TCP connect and TLS share the existing two-second retry deadline. A TCP connect timeout does not populate the TLS table. The bounded table holds up to 64 entries, and a different host still receives its own retry. In-flight attempts that started before the first timeout can still overlap.
- Main-PC Windows Rust 145 PASS, 12 ignored, and Android JVM 41 PASS. The reviewed ARM64 APK SHA-256 `7e31d0e407930e29f25af0ec83c214bccd30c257bd1ddc9f67c4941054cf5eda` embeds native SHA-256 `ad8478516c0197936c41d7cdd9b03f4ad8809026454531d2cb87e92fe89d3266`. The debug signer, min SDK, payload and alignment were verified. These regressions establish fewer repeated dials to an identical unresponsive peer. A matched mobile timing result is a separate check.
- Physical Android 13, `98c342a`, validated Wi-Fi, zero USB reverse tunnels. Replaced only the debug package with owner consent and preserved its data. The pulled APK matched the verified SHA-256, the cold launcher took 2,464 ms, and the proxy entered foreground. During the short debug capture, 10 full-name retries were skipped after recent timeouts and 70 retry events were observed. Some DC 203 sessions still pinned after roughly 13–14 seconds and closed with zero downstream bytes. Scoped `CfWs80` media routes had a mixture of protocol bytes and client EOF before response. These measurements show the new code path executing on the handset and remaining cold route delays.
- The same source also produced verified ARM32 APK `b1a9e2a95daadcc83aea99da15db15fe48980ff7995daf7a18e28cf90f5f0a66` and Universal APK `c98ae8d35f031342f7e507722917256527d9058b739384c9909b6de51fd90184`. ARM32 embedded native SHA-256 is `20bce5dee0b8a54768922b5e700126f28c625ddb350e30aa741d89e897a0f747`. Both APKs passed debug identity, signer, payload and alignment checks. The handset ran the ARM64 APK.
- Owner repeat on `98c342a`, physical Android Wi-Fi, CF WS/80 enabled, with previously downloaded media cleared before reopening the feed. Downloads began within about one minute, briefly stalled again, and then resumed quickly. Newly opened media loaded with some delay. Sending messages and a photo to Saved Messages passed in this run. The Telegram proxy ping displayed 425 ms. Functional media comparison is PARTIAL: both approved candidate runs had an approximately one-minute qualitative cold wait and no matched file-timing series.
- Later debug records show two opted-in `CfWs80` media DC −2 sessions delivered 30,056,759 and 34,707,221 bytes before client EOF. There were also Direct WSS media sessions returning `-404`, and CF media routes pinned after 10.3 seconds with no downstream bytes before client EOF. Later viable DC −2 Direct WSS and DC 203 CF attempts pinned in 122–309 ms and delivered payload. These are connection-level observations with no association to particular chats or files.
- Release readiness is BLOCKED by unresolved cold media stalls, inherited Android Lint errors and missing acceptance evidence. Latest LTE functional transfer, API 21–23 physical compatibility, matched long-running or background measurements and standalone update handoff remain NOT TESTED. No merge, push, release, signing, or production-package change was made.

---

## Stage 3: P0 Cold Media Start, MTProto `-404` & Android Lint (`fix/media-cold-start`, 2026-12-06)

- **Baseline branch / SHA**: `fix/android-verified-stability` @ `9c29a8f225d8092a7e1342848c45c27bc288e1dd` (clean tree; isolated worktree `tgws-media-cold-start`; `main`, `fix/proxy-stability`, `fix/telegram-app-update`, `fix/lte-route-stability`, `fix/android-verified-stability`, `feat/calls`, `feat/midnight-flight-ui`, and production `dev.wendercurent.tgws` untouched).
- **Release diff baseline**: `84` commits ahead of common ancestor `a6f66f4` with public product `main` (`57 files changed, +14704/-1229`); `5` code commits (`13 files changed, +993/-48`) ahead of `9c29a8f`.
- **Agent Skills applied**: `tgws-workspace-safety`, `tgws-network-testing`, `tgws-regression-audit`, `tgws-device-testing` (pre-test read-only baseline & consent gate), `tgws-release-gate`, plus `systematic-debugging`, `test-driven-development` (red/green per fix), `rust-async` (cancel-safe `AsyncReadExt::read` + `tokio::select!`), `requesting-code-review`, and `verification-before-completion`.

### Root Causes Diagnosed from Real Android 13 Traces (`media-live-98c342a.jsonl`, `sni-cooldown-post-photo.json`, `phone-sni-wifi.log`)
1. **Terminal MTProto `-404` double-firing `InvalidEnvelope` & prematurely cooling down `DirectWss` (`4ebd816`)**:
   - *Files*: `src/trace.rs`, `src/proxy.rs`, `src/routing.rs`.
   - *Evidence*: On real Android 13 (`signed_dc = -2`), 12-byte and 16-byte Padded Intermediate `-404` (`AUTH_KEY_NOT_FOUND`) responses from Telegram's DC 2 media server (`kws2-1.web.telegram.org` and `kws2.<cf-domain>`) emitted `TransportError(-404)` followed immediately by `InvalidEnvelope` on trailing bytes in the same WebSocket frame, counting as 2 failures in 0 ms, revoking `DirectWss` preference/hints, and pushing Telegram's immediate media temp-key re-auth onto 10.3s `CfWss` TLS timeouts.
   - *Fix*: Disabled `ReplyObserver` immediately upon observing a terminal `ReplyClass::TransportError(_)` and guarded `bridge_ws_detailed` / `bridge_tcp_observed` against emitting `InvalidEnvelope` after `transport_error`; raised the cooldown threshold specifically for `Evidence::TransportError(-404)` to `4` consecutive errors (surviving normal 2–3 socket parallel `authKeyMediaTemp` refreshes while still cooling down persistently wrong endpoints in <0.5s).
2. **Dead-client dialing & zombie upstream sockets (`5326e81`)**:
   - *Files*: `src/proxy.rs`.
   - *Evidence*: In `media-live-98c342a.jsonl`, >20 sessions pinned at `11,749–23,433 ms` and immediately ended in `0–16 ms` with `client_eof`, `up_bytes = 52..21,538`, `down_bytes = 0` (`resp = false`). Because `serve_core` never observed local `conn_read` EOF while dialing, timed-out Telegram connections kept holding `dial`/`CF`/`family` permits for 10+ extra seconds and opened zombie `CfWs80` sockets that failed to record `ProtocolResponse`.
   - *Fix*: Added bounded cancel-safe `watch_client_closed` (`<= 64 KiB` local pre-pin buffer) + `PrependReader` in `serve_core` so local client EOF/reset aborts hung dials immediately without sending bytes to unpinned upstreams and without falsely penalizing the candidate; added `secure` and dial/failure/cooling counters to `route_pinned`.
3. **20-domain `CfWss` TLS/443 timeout spiral & full-SNI retry storm (`e5ef62a`)**:
   - *Files*: `src/ws.rs`, `src/cfproxy.rs`, `src/routing.rs`, `src/proxy.rs`.
   - *Evidence*: Real Android probes (`phone-sni-wifi.log`, `phone-sni-first.log`) showed 0/24 `CfWss` TLS/443 handshakes completing (both base & full SNI timed out in 3.05s). On `98c342a`, 20 shuffled CF domains × 2 TLS/443 attempts/session × 3–5s burned 10–20s per cold session across every DC before reaching user-opted-in `CfWs80` or `TcpFallback`, and `CF_FULL_SNI_TIMEOUTS` (keyed by full `kws<dc>.<domain>` for only 15s, no in-flight dedup) still allowed 70 redundant `cf_sni_retry` events.
   - *Fix*: Keyed `CF_FULL_SNI_TIMEOUTS` by `(network, base_zone, peer)` with 60s TTL + RAII in-flight retry deduplication (preserving `NotValidForName` verified full-hostname retry and untrusted-cert refusal); bounded per-session CF TLS/443 timeout spend to `2.5s` when another user-allowed fallback (`WorkerWss`, opted-in `CfWs80`, `Tcp`) remains; added a monotonically epoch-fenced 2-distinct-domain CF TLS timeout cooldown (`30s..120s`) with a single exclusive half-open probe in `routing::Manager` (only active in `automatic` mode when fallback candidates remain; never alters `DirectWss`, manual order, or TLS opt-in policy); preserved valid cached Cloudflare IP across TLS-only timeouts so immediate `CfWs80` fallback avoids redundant DNS/DoH lookups.
4. **36 Android Lint errors fixed without suppressions (`119d3e4`, `f4a1590`)**:
   - *Files*: `InfoTab.kt`, `ProxyTileService.kt`, `ProxyController.kt`, `ProxyService.kt`, `ic_github.xml`, `ic_tabler_brand_github.xml`, `ic_tabler_palette.xml`, `ic_tabler_refresh.xml`.
   - *Fix*: Replaced API 23 `context.getSystemService(ClipboardManager::class.java)` with `ContextCompat.getSystemService`; annotated `ProxyTileService` with `@RequiresApi(Build.VERSION_CODES.N)` and routed callers through API-guarded `ProxyTileSync.requestSync` (preventing API 21–23 `NoClassDefFoundError`); guarded `NET_CAPABILITY_VALIDATED` with `SDK_INT >= M`; added leading zeros in all 4 VectorDrawable paths (preventing API 21–22 crashes). `minSdk = 21` preserved.

### Verification Results (Pre-Device-Install Gate)
- **Main PC Rust unit & integration suite** (`cargo test --locked --offline --lib -- --test-threads=1`): **`PASS`** (`152 passed; 0 failed; 12 ignored`, +7 new TDD regressions covering `-404` trailing bytes, `-404` burst resilience, client-EOF dial abort, base-zone/in-flight full-SNI dedup, epoch-fenced CF-TLS timeout breaker, and cold DC 203 single-timeout `CfWs80` fallback).
- **Main PC Rust Clippy** (`cargo clippy --locked --offline --all-targets`): **`PASS`** (`0` new warnings; same 25 pre-existing warnings).
- **Main PC loopback load fixture** (`parallel_load_measures_first_byte_complete_record_and_throughput`): **`PASS`** (`31/31` clients exact 128 KiB, `31/31` upstream tasks joined; 16-client wave median TTFB `666 ms`, first complete 32 KiB record `669 ms`, aggregate `2.31 MiB/s`).
- **Main PC Android JVM tests** (`:app:testArm64DebugUnitTest`): **`PASS`** (`41/41`).
- **Main PC Android Lint** (`:app:lintArm64Debug`): **`PASS`** (`0 errors`, down from `36 errors` on `9c29a8f` / `7a886ff`).
- **Dual-ABI native `.so` build** (`build_so.bat`, commit `f4a1590`): **`PASS`**:
  - `arm64-v8a`: `2,590,304` B, ELF `LOAD` `p_align = 0x4000` (16 KiB), SHA-256 `4B03F457902ACF79F24A7E666EAB111582C1D0B4ECCC8F5398FAEC7A1BEB56C0`.
  - `armeabi-v7a`: `1,738,124` B, API 21, SHA-256 `516CC804D25F3E6C5A62B780808E4F40561E8CECF405D1317E806D71C2EE5597`.
- **Debug APK assembly & cryptographic provenance** (`minSdkVersion=21`, `targetSdkVersion=35`, `versionCode=1251`, `com.amurcanov.tgwsproxy.rustdev`, ZIP alignment verified including `-P 16` for ARM64 & Universal, embedded `.so` SHA-256 verified byte-for-byte): **`PASS`**:
  - `app-arm64-debug.apk` (`19,453,884` B): SHA-256 `46CCB8B00C8449023FC2CC4214ADF2ACED8B29107ACBCD444A42DDC5A3B3062C`
  - `app-arm32-debug.apk` (`19,107,899` B): SHA-256 `D9ED4687AC7CE1DD0B0E513D8DE509E7C52A08507E99B4D80BAA85C02D7F9997`
  - `app-universal-debug.apk` (`20,622,943` B): SHA-256 `D5482DFB0A863F85AE78BBCA9ADA62C13CF1789B5E146BEB090D7C1959E7F47B`
- **Read-only Android 13 baseline check (`98c342a` currently installed)**: validated Wi-Fi (`Cellular active networks: {}`), 0 ADB reverse rules, `com.amurcanov.tgwsproxy.rustdev` PSS `152,627 KiB` (Native Heap `7,484 KiB`), `org.telegram.messenger` present (`org.telegram.messenger.web` absent).
- **Physical Android 13 Wi-Fi cold media / warm transfer comparison (`f4a1590`)**: **`NOT TESTED`** (awaiting owner consent to install `app-arm64-debug.apk` over debug package `com.amurcanov.tgwsproxy.rustdev`).
- **Physical Android 13 LTE/4G + Wi-Fi↔LTE handover**: **`NOT TESTED`** (handset currently on Wi-Fi; awaiting owner consent to switch radio during testing).
- **Standalone Telegram `org.telegram.messenger.web` update**: **`BLOCKED`** (standalone package not installed on handset).
- **Release Gate Verdict (`tgws-release-gate`)**: **`BLOCKED`** (code/lint/automated gates PASS; physical Android Wi-Fi & LTE acceptance evidence required before merge/release candidate approval).

### Round 1 Physical Android 13 Field Verification (`f4a1590`) & Live Defects Exposed
- **Install & provenance**: Installed `app-arm64-debug.apk` (`f4a1590`) onto `com.amurcanov.tgwsproxy.rustdev` (`--user 0 -r`) with owner consent; on-device `sha256sum` matched `46CCB8B0...562C` byte-for-byte; cold launch `2,809 ms`, `0` crashes, `0` ADB reverse tunnels, production `dev.wendercurent.tgws` untouched.
- **Owner field scenarios**: Tested (1) Wi-Fi + Wi-Fi WS/80 ON, (2) Mobile LTE + Cellular WS/80 ON, (3) Wi-Fi + WS/80 OFF. Messages, file sends, and file downloads succeeded across all three modes; owner reported one temporary video-note upload stall before eventual completion, and noted missing Wi-Fi WS/80 opt-in suggestion when TLS fails on Wi-Fi.
- **Live logcat telemetry (`1,359` lines) & memory**:
  - `DirectWss` media (`kws2-1.web.telegram.org`) pinned in `398–412 ms`, first response `177–476 ms`, delivered `2,046,388 B` and `1,842,580 B` cleanly (`0` `-404`, `0` `InvalidEnvelope`, `0` `cf_sni_retry` storms, `0` 10–23s zombie `client_eof down=0` stalls).
  - Post-test `TOTAL PSS`: `139,157 KiB` (down from `152,627 KiB` on `98c342a`).
  - **Three live-device bugs exposed by Round 1 telemetry and fixed atomically**:
    1. **`WsPool::check_idle()` pre-init `OP_PING` (`e7792a7`)**: `0/11` pool hits (`pool_checkout result=stale wait_ms=216 skipped_stale=3` just `40–258 ms` after refilling) because Telegram `kws2.web.telegram.org` closes sockets receiving `OP_PING` before the 64-byte MTProto `relay_init`. Replaced with passive bounded `fill_buf()` liveness probe (`5 ms`, zero wire writes, absorbs TLS 1.3 `NewSessionTicket`, immediately evicts `FIN`/`RST`/`OP_CLOSE`) and raised `MAX_CHECKOUT_PROBES` to `MAX_POOL_SIZE`.
    2. **Large upload `WS_WRITE_TIMEOUT = 5s` abort & false `DirectWss` cooldown (`49c9228`)**: matched owner's exact video-note stall (`ordinal=404 dc=2 up_bytes=530193 down_bytes=0 reason=upstream_write duration_ms=7767` -> `Evidence::PeerFailure` -> ~13s `DirectWss` cooldown). Added `WS_DATA_WRITE_TIMEOUT = 15s` for `send_data`/`send_batch` and TCP data writes (preserving `5s` for `relay_init`), bounded (`<= 3x`) `first_response_wait` extension while `up_bytes` actively advances, and distinguished `upstream_write_timeout` (`Evidence::ResponseTimeout`).
    3. **Opt-in Wi-Fi WS/80 suggestion (`0dbae50`)**: extended `Ws80SuggestionSnapshot` (`cfWs80Wifi`), `Ws80SuggestionPolicy` (`Ws80SuggestionTarget.WIFI` vs `CELLULAR`), `ProxyService`, `ConnectionTab`, and EN/RU strings so all-TLS-failed Wi-Fi networks suggest enabling Wi-Fi WS/80 in Settings (strict opt-in default OFF; never triggers when `workingRoutes > 0` or `hasRecentPayload`; never auto-enables).

### Round 2 Automated Verification, Provenance & Physical Android 13 Acceptance (`0dbae50`)
- **Automated gates on `0dbae50`**:
  - Rust `cargo test --locked --offline --lib -- --test-threads=1`: **`PASS`** (`156 passed; 0 failed; 12 ignored`).
  - Rust `cargo clippy --locked --offline --all-targets`: **`PASS`** (`0` new warnings; 25 pre-existing).
  - Android JVM `:app:testArm64DebugUnitTest`: **`PASS`** (including new Wi-Fi/Cellular `Ws80SuggestionPolicyTest` coverage).
  - Android Lint `:app:lintArm64Debug`: **`PASS`** (`0 errors`, `minSdk = 21`).
- **Dual-ABI `.so` & Debug APK provenance (`0dbae50`, `minSdk=21`, `targetSdk=35`, `versionCode=1251`, `zipalign -c -P 16 4` OK, `arm64-v8a` ELF `p_align=0x4000` OK, embedded `.so` SHA-256 verified)**:
  - `arm64-v8a/libtgwsproxy.so` (`2,593,152` B): `DDC02857796315525E8F359E2AE80DFDD322B446B129A056BD13F76272F249BC`
  - `armeabi-v7a/libtgwsproxy.so` (`1,740,492` B): `079168D75C77A9FDF0B65F124E82775406FC8920B16A27B6233A37B65D445D1F`
  - `app-arm64-debug.apk` (`20,915,496` B): `C4AE7E9123B53065D4F768C84C850DD8CF236BEAC950D84D2182260D69E60C58`
  - `app-arm32-debug.apk` (`20,223,608` B): `30DB4E27D068AD0A8E13360F7E203D18513E05BEB92423E017E758E5FA5C9860`
  - `app-universal-debug.apk` (`22,084,555` B): `DFF72049DE13C569B18389CD1ABFD80AFD4BE8D701A56EBDA564FA977ABB3452`
- **Physical Android 13 Round 2 field test (`0dbae50`, 20-minute live run `21:35–21:54`)**:
  - Install & cold launch: **`PASS`** (on-device `base.apk` SHA-256 `c4ae7e91...60c58` exact match, cold launch `1,767 ms`, persistent `PID 19518`, `0` crashes, `0` restarts, `0` ADB reverse tunnels, production `dev.wendercurent.tgws` untouched).
  - Wi-Fi (WS/80 OFF and ON, cleared media cache): **`PASS`** (`↑15.7 MB ↓28.7 MB` / `46.5 MB` session total across `101/101` validated sessions, `bad=0`, `ws=30`, `cf=63`).
  - `WsPool` reuse: **`PASS`** (`pool=16/48` total; `8/8` `DirectWss` checkouts in captured window hit pool in `5–8 ms` with `skipped_stale=0`, pinning main `dc=2` and media `dc=-2` in `8–40 ms` and delivering first byte in `68–83 ms` vs `589–693 ms` in Round 1).
  - Multi-MB parallel upload (`DirectWss` `dc=2`): **`PASS`** (`4` parallel sockets uploaded `3.02 MB + 2.58 MB + 2.20 MB + 1.45 MB = 9.24 MB` over `26 s` with `0` `upstream_write` / `upstream_write_timeout` errors and `0` false cooldowns).
  - Cold `DC 203` fallback: **`PASS`** (`5.2 s` cold pin via 2-domain `cf_tls_epoch_cooldown` -> opted-in `CfWs80`, `first_downstream_payload 56–104 ms`, immediately promoted to `route_preferred`, eliminating prior `13–20 s` `down=0` stalls).
  - Mobile LTE + Wi-Fi↔LTE handover: **`PASS`** (operator blocked TLS/443 on cellular as expected; opted-in Cellular `CfWs80` worked reliably; returned cleanly to Wi-Fi `epoch=5` without restarting proxy).
  - Background / screen-off pause & wake recovery: **`PASS`** (idle sockets aged cleanly at `60 s`; post-wake Telegram reconnects hit `WsPool` in `6 ms`, pinned in `8–9 ms`, first byte `68–76 ms`).
  - Memory (`dumpsys meminfo` after 20 min Wi-Fi + LTE + media + screen-off): **`PASS`** (`TOTAL PSS 146,960 KiB`, Native Heap `8,516 KiB`, Dalvik Heap `11,548 KiB`; below `98c342a` baseline `152,627 KiB`).
- **Remaining unverified / out-of-scope matrix items**:
  - Standalone `org.telegram.messenger.web` in-app APK update flow: **`BLOCKED`** (package not installed on handset).
  - Physical Android API 21–23 device & physical ARM32-only device runtime: **`NOT TESTED`** (build, `minSdk=21`, 0-error Lint, and dual-ABI packaging verified; hardware unavailable).
  - Experimental `cf_h2_media` (HTTP/2 media) live device test: **`NOT TESTED`** (remains opt-in OFF by default; Rust unit/integration suite PASS).
  - Multi-hour background Doze/battery drain soak: **`NOT TESTED`** (short screen-off background pause PASS).
- **Release Gate Verdict (`tgws-release-gate`)**: **`READY WITH LIMITATIONS`** (candidate on `fix/media-cold-start` passes all Rust, Clippy, JVM, 0-error Android Lint, dual-ABI 16 KiB provenance, and physical Android 13 Wi-Fi/LTE/upload/cold-media/handover/short-background checks; remaining gaps are explicitly listed above as `NOT TESTED` / `BLOCKED`. No merge, push, release tag, signing, or production `versionCode`/`versionName` change performed pending explicit owner approval).

### Round 3 Pre-Flight: Permanent Android Emulator Stand (`D:`), A/B/C Comparative Audit vs Original `v1.2.3` & 5 Core Stability Fixes (`e651df2`, `4317b83`)
- **Permanent Android Emulator Stand (`tgws-emulator-testing`, committed in `1ff163a`)**:
  - Installed official Android SDK, portable Temurin JDK 17, `emulator` `37.3.10.0`, and `system-images;android-30;google_apis;x86_64` (Android 11 / API 30 with built-in Google `libndk_translation.so` supporting `arm64-v8a` + `armeabi-v7a`) strictly on drive `D:` (zero drive `C:` bloat; WHPX hardware acceleration verified).
  - Installed unmodified official APKs side-by-side on persistent AVD `TGWS-Test-Android` (`emulator-5554`, zero `adb reverse`):
    - **A (Original upstream)**: `com.amurcanov.tgwsproxy` (`v1.2.3`, `versionCode=123`, `minSdk=24`, ARM64 APK SHA-256 `4C6F0649...C71FE699`).
    - **B (Published stable)**: `dev.wendercurent.tgws` (`v1.1.0`, `versionCode=1251`, `minSdk=21`, ARM64 APK SHA-256 `1F53845C...77B619759`, verified against GitHub `SHA256SUMS.txt`).
    - **C (Current debug candidate)**: `com.amurcanov.tgwsproxy.rustdev` (`minSdk=21`, `0dbae50` baseline -> `4317b83` updated).
    - **Telegram official standalone**: `org.telegram.messenger.web` (`v13.4.4`, `versionCode=74079`, SHA-256 `3C4639D6...C99D7B9`, signed-out clean state).
- **Source & Live A/B/C Comparative Audit (Emulator synthetic MTProto `0xDDDDDDDD` `req_pq_multi -> resPQ` across 7 DCs `2, -2, 4, -4, 1, 5, 203`, 5x repeats, 8-socket parallel burst, 40s idle pause — `39` total trials; strictly separated from physical-phone evidence)**:
  - **Upstream vs release binary distinction**: `amurcanov v1.2.3` release APK defaults to `CloudFlare CDN = ON` (`isDcAuto = true`) with empty Direct DC IPs over TLS/443 (failing `0/39` on a network where CF TLS/443 handshakes time out), whereas post-`v1.2.3` `upstream/main` (`540e588`) enables plaintext WS/80 (`DISABLE_SECURE=true`) + `NoVerify` by default (explicitly rejected under TGWS security invariants).
  - **Matched Direct DC comparison (`A2` `v1.2.3` with CF OFF vs `B1` `v1.1.0` vs `C1`/`C2` `0dbae50`; true statistical medians audited after catching `MtprotoBench.java:210` upper-median on even `n` and `B1` `DC 203 -> DC 2` misrouting)**:
    - `A2` (`v1.2.3` Direct) achieved `82–320 ms` cold Direct (true median **`153.5 ms`**, `n=4`) and `80–82 ms` after a 40s idle pause, **but failed `0/4` `DC 2` sockets (`2/8` total) in `burst8_parallel`** because `v1.2.3` uses `WS_POOL_MAX_AGE = 120 s` without liveness checking and hands out Telegram-closed (`60 s`) sockets directly.
    - `B1` (`v1.1.0` default) reached `30/39` raw responses, of which `8` `DC 203` trials were misrouted to `DC 2` (`DC_OVERRIDES 203->2`), giving an honest target-DC success rate of **`22/39`** (cold Direct true median **`530.5 ms`**).
    - `C1`/`C2` (`0dbae50`) achieved `6/6` Direct (`C1`, cold Direct true median **`298.0 ms`**) and `8/8` (`C2`, opt-in Wi-Fi WS/80, `39/39` total, cold Direct true median **`386.5 ms`**) with zero stale-socket deaths, **but** had two real pool regressions: (1) `PRECONNECT_TOTAL = 2` caused 4 `WS pool refill failed` errors in the first 5s (`DC 2` cold `1063 ms`), and (2) `WS_POOL_REUSE_MAX_AGE = 35 s` with no active-slot rotation replenishment degraded `post_idle_40s` `DC 2`/`-2` to `591–975 ms`.
- **5 Confirmed Non-Security Core Stability Fixes (TDD Red -> Green, 2 atomic commits)**:
  1. **`e651df2` (`fix(pool)`)**:
     - Raised `PRECONNECT_TOTAL` `2 -> 4` (keeps per-host `1` and interactive `TOTAL = 16` completely disjoint), sorted `WsPool::warmup()` deterministically, and preserved `WsError::Busy` in `connect_one_ws_result()` so transient preconnect contention never triggers exponential `refill_failures` backoff.
     - Triggered immediate epoch-fenced background `schedule_refill` on `WsPool::get` hit (guarded against duplicate concurrent refills by per-slot atomic `refilling.compare_exchange(0, 1)`).
     - Raised `WS_POOL_REUSE_MAX_AGE` `35 s -> 50 s` (safely below Telegram's `60 s` server idle close, passively checked by 5ms `check_idle()`) and added bounded active-slot rotation replenishment (`1` socket while active within `WS_POOL_ACTIVE_REFILL_WINDOW = 300 s`, stopping rotation cleanly after 5 minutes of inactivity to bound background wakeups and handshakes; multi-hour battery drain remains `NOT TESTED`).
     - Added transparent `from_pool` redial on `relay_init` write failure (with freshly minted `relay_init` keys strictly before `bridge_ws_detailed` sends any client MTProto payload) without dropping the Telegram client or falsely penalizing `DirectWss`.
  2. **`4317b83` (`fix(routing,dns)`)**:
     - Added `SkipReason::RouteProbing` to bounded `busy_indices` retry (`pass < 2`, `200 ms / 350 ms` = max `550 ms` backoff, cancel-safe on `watch_client_closed` & `network_changed`) so concurrent sibling sessions ride a recovering half-open probe instead of failing immediately with `routes_exhausted`.
     - Added bounded DoH alternate-IP fallback on `WsError::Tcp(_)` in `cf_connect_in_epoch`'s `DnsLookupDecision::Proceed` branch (matching `connect_resolved_cf` and caching working DoH IPs while keeping DNS probe/outage gates intact).
- **Independent Audit & Test/Clippy Cleanup (`70bed0b`, `#[cfg(test)]`-only — zero production `.so` change vs `4317b83`)**:
  - Updated ignored test `sticky_listener_pins_one_init_and_rejects_cross_epoch_upgrade` (`src/cold_probe.rs`) for the active `-404` cooldown threshold (`4`, from `4ebd816`) while keeping 100% of init-pinning, no-main-host-fallback, `MIN_FAILED_SESSION_TIME`, cross-epoch rejection, and network-handover checks intact -> **`PASS`** (`1 passed; 0 failed` in `0.89 s`).
  - Removed the test-only Clippy `assertions_on_constants` warning in `src/proxy.rs:6144` via compile-time `const _` assertion + `black_box` bounds check -> **`0` new Clippy warnings** across `--all-targets` (25 pre-existing only).
  - **Audit edge-case finding in `4317b83` (`src/cfproxy.rs:1381`, documented honestly without invalidating tested Round 3 binary)**: `cf_connect_in_epoch`'s `Proceed` arm invokes `resolve_doh_classified(domain, epoch, None)`, which races system `tokio::net::lookup_host` alongside the 4 HTTPS DoH endpoints. On a `WsError::Tcp(_)` caused by an ISP-sinkholed system-DNS IP, the hot OS DNS cache can beat HTTPS DoH in `<1 ms` and re-return the same IP; also on a `WsError::Tcp(TimedOut)` primary failure, worst-case single-domain dial budget can reach `2 × CFPROXY_DIAL_PHASE_TIMEOUT` (`8 s`). Recommended for a small targeted follow-up (DoH-only helper + capped alternate timeout) if owner wishes to rebuild and re-verify before or after `v1.2.0`.
- **Automated Verification & Full Dual-ABI Provenance (`4317b83` native / `70bed0b` test-only HEAD)**:
  - Rust `cargo test --locked --offline --lib -- --test-threads=1`: **`PASS`** (`164 passed; 0 failed; 12 ignored`).
  - Rust ignored regressions: `sticky_listener_pins_one_init_and_rejects_cross_epoch_upgrade` **`PASS`** (`0.89 s`); `cold_warm_idle_matrix` (`TGWS_IDLE_SECONDS=5`, `pool=0,1,4`, 9 signed DCs) **`PASS`** (`pool=4 concurrent_20: 20/20 valid, median 16 ms, max 29 ms`).
  - Rust `cargo clippy --locked --offline --all-targets`: **`PASS`** (`0` new warnings; 25 pre-existing).
  - Android JVM `:app:testArm64DebugUnitTest`: **`PASS`**.
  - Android Lint `:app:lintArm64Debug`: **`PASS`** (`0 errors`, `0 warnings` in SARIF, `minSdk = 21`, zero Lint suppressions).
  - **Verified public Git history (`git ls-remote origin`)**:
    - Real public `origin/main` = **`575f56c`** (`Update download link to version 1.1.0`, 1-line edit in `README.md` on top of `a6f66f4`). Therefore `fix/media-cold-start` is **NOT** a fast-forward over `575f56c` (1 diverged commit in `README.md`; clean merge/rebase required upon owner-approved integration).
    - Real public tag `v1.1.0` = **`6080a46`** (`docs(audits): add proxy stability fix report`), exact ancestor of `HEAD` (`88` commits `6080a46..70bed0b`). Local `main` (`540e588`) is upstream and must NOT be merged into.
  - Security invariants: **`PASS`** (`webpki_roots` strict TLS enforced everywhere, zero `NoVerify`, `CFPROXY_PLAIN_WS80`/`CF_WS80_WIFI`/`cf_h2_media` OFF by default, `feat/calls` isolated, zero secrets or private paths).
  - **Dual-ABI `.so` & Debug APK provenance (`4317b83`, byte-identical for `70bed0b`, `minSdk=21`, `targetSdk=35`, `versionCode=1251`, `zipalign -c -P 16 4` OK, `arm64-v8a` ELF all 4 `LOAD` segments `0x4000`, all embedded `.so` SHA-256 verified)**:
    - `arm64-v8a/libtgwsproxy.so` (`2,609,720` B): `314196BD3169C2E6884CF94BE9DF097063E9D867B6C9E53D34A2CCDE363A6B5D`
    - `armeabi-v7a/libtgwsproxy.so` (`1,753,900` B): `554987C83FF48DF404FD6C405E51BCF11F3546552674BD7E77D140A219E3B7EC`
    - `app-arm64-debug.apk` (`20,882,898` B): `D73E4462600B95F096D6843E8158D237255F6A744FC753BBB8057C0B4A5BA5B5`
    - `app-arm32-debug.apk` (`20,189,351` B): `AC26AC19FDFC23D17AB6EA7125D543D9DD99806933B557134FE7325E78A0FF06`
    - `app-universal-debug.apk` (`22,051,596` B): `613D01EBEDDE2975AF8AA51885E4881228C5E6C7BBEF3646F4B49E02A13984BE`
- **Post-Fix Emulator Synthetic MTProto A/B/C (`4317b83` on `emulator-5554`, true medians, `39` trials, on-device `base.apk` SHA-256 `D73E4462...5BA5B5`)**:
  - **`C3-cand-4317b83-default` (WS/80 OFF)**: `0` `WS pool refill failed` errors; cold Direct `4/4` (`211/91/93/84 ms`, true median **`92.0 ms`** vs `C1` `298.0 ms` / `A2` `153.5 ms` / `B1` `530.5 ms`); `repeat5_dc2` **`89 ms`** & `repeat5_dc-2` **`88 ms`**; `burst8_parallel` `6/6` Direct (vs `A2` `2/6` with `0/4` `DC 2`); `post_idle_40s` `DC 2` **`93 ms`** & `DC -2` **`95 ms`** (`10.5x` / `6.2x` faster than `C1` `973 / 591 ms`).
  - **`C4-cand-4317b83-ws80` (opt-in Wi-Fi WS/80 ON)**: **`39/39` (100%)** across all 7 DCs (`burst8` true median **`110.0 ms`** all 8/8 / **`107.0 ms`** Direct 6/6; `post_idle_40s 4/4` with `DC 2` **`131 ms`** & `DC -2` **`88 ms`**; `Native Heap 15,312 KiB`).
- **Real Telegram A/B/C Functional Comparison on Android 11 Emulator (`TGWS-Test-Android`, API 30, `org.telegram.messenger.web` v13.4.4, strictly in Saved Messages, unique cryptographically random per-run files eliminating Telegram server-side dedup, zero `adb reverse`, strictly separated from physical Android 13)**:
  - *Timing methodology note*: UI wall-clock timings (`text_3x`, `voice_3s`, `round_video_3s`, `post_idle_60s`) include a fixed ~`3.0 s` `Wait-NoSending` script polling floor (`1.2 s` sleep + `uiautomator dump` + `adb pull` ≈ `1.8 s`), and `Send-DocFile` adds ~`2.5 s` discrete polling quantization. Actual proxy latency from `logcat` is measured separately (`pool_checkout(hit)` true median `7–10 ms`, `min 5 ms`; `first_downstream_payload` true median `96.5–129.5 ms`, `min 51–74 ms`). Single-run differences are NOT presented as statistically proven advantages.
  - *Note on single-run `2 MiB` upload delta (`A-direct 5.03 s` vs `C-default 10.53 s` / `C-ws80 7.27 s`)*: existing logs show ~`2.5 s` UI polling quantization plus immediate post-media pool drain in `tgm2-C-default` (`1` pooled `DC 2` socket `24 ms` + `3` fresh dials `373 / 1672 / 1692 ms` vs `4/4` pooled `7–21 ms` in `tgm3-A-direct`); on `tgm4-C-ws80` `2 MiB` dropped to `7.27 s` (faster than `B-ws80 8.41 s`), and on `15 MiB` `C-default` (`25.79 s`) beat `A-direct` (`26.56 s`). Multi-run statistical analysis is deferred to the post-`v1.2.0` backlog.
  - **Out-of-the-box Defaults (`tgm2`)**:
    - **`A-default` (`amurcanov v1.2.3`)**: **`FAIL`** — cold connect timed out (`>45 s`, `акт:38`, `↑0 B ↓0 B`, `Native Heap 18,876 KiB`).
    - **`B-default` (`TGWS v1.1.0`)**: cold start `4,519 ms`, 3× text `3011/3002/2991 ms`, gallery (2 unique noise PNG + 5s MP4) `9,950 ms`, 3s voice `2,984 ms`, 3s round video `3,023 ms`, unique `2 MiB` upload `10,471 ms`, unique `15 MiB` upload `27,964 ms`, uncached `2 MiB` download `1,307 ms` (`SHA-256 OK`), `60 s` post-idle `3,630 ms`, `↑51.45 MB ↓13.59 MB`, **`3` `client_eof down=0` drops (`ош:9`)**, `0` crashes.
    - **`C-default` (`4317b83` RC)**: cold start **`3,970 ms`** (`-549 ms` vs `B`), 3× text `2989/2978/3031 ms`, gallery **`7,640 ms`** (`-2.31 s` / `30%` faster vs `B`), 3s voice `3,058 ms`, 3s round video `2,980 ms`, unique `2 MiB` upload `10,533 ms`, unique `15 MiB` upload **`25,793 ms`** (`-2.17 s` vs `B`), uncached `2 MiB` download `1,344 ms` (`SHA-256 OK`), `60 s` post-idle `3,624 ms`, `↑50.96 MB ↓12.21 MB`, `9/9` `DirectWss` `media_diag` (`first_resp_med = 91 ms`), `pool_hits=29 / stales=0`, **`0` `client_eof down=0`**, `0` `-404`, `0` `upstream_write_timeout`, `0` crashes.
  - **Matched Direct DC (`tgm3`, `A-direct` `v1.2.3` CF OFF)**: cold start `4,103 ms` (`C-default` faster by `133 ms`), gallery `7,495 ms`, `2 MiB` upload `5,029 ms`, `15 MiB` upload `26,562 ms` (`C-default` faster by `769 ms`), `2 MiB` download `1,244 ms` (`SHA-256 OK`), `60 s` post-idle `3,539 ms`, `↑48.5 MB ↓12.2 MB`, `Native Heap 16,884 KiB`, `0` crashes (`1` TLS timeout error).
  - **Matched Opt-in Wi-Fi WS/80 (`tgm4`, `C-ws80` vs `B-ws80`, with deleted `attachPath` forcing truly uncached parallel `2 MiB + 15 MiB` downloads)**:
    - **`B-ws80` (`v1.1.0`)**: cold start `4,353 ms`, gallery `7,650 ms`, `2 MiB` upload `8,415 ms`, `15 MiB` upload `26,242 ms`, parallel uncached downloads `2 MiB` `1,250 ms` (`SHA-256 OK`) + `15 MiB` **`12,156 ms`** (`SHA-256 OK`), `60 s` post-idle `3,575 ms`, `↑52.32 MB ↓28.15 MB`, **`ош:17` (`7` `client_eof down=0`)**, `0` crashes.
    - **`C-ws80` (`4317b83` RC)**: cold start **`3,802 ms`** (`-551 ms` vs `B`), gallery **`6,902 ms`** (`-748 ms` vs `B`), `2 MiB` upload **`7,270 ms`** (`-1.14 s` vs `B`), `15 MiB` upload `27,846 ms`, parallel uncached downloads `2 MiB` **`1,231 ms`** (`SHA-256 OK`) + `15 MiB` **`9,992 ms`** (~`12.6 Mbps`, `SHA-256 OK`, `-2.16 s` / `21.7%` faster vs `B`), `60 s` post-idle `3,655 ms`, `↑50.10 MB ↓27.74 MB`, `pool_hits=29 / stales=0`, **`ош:2` (`0` `client_eof down=0`)**, `Native Heap 16,336 KiB`, `0` crashes.
- **Standalone Telegram (`org.telegram.messenger.web` v13.4.4 -> real offer) In-App Update Verification on Emulator (`tgupd3`, `4317b83`)**: **`PASS` (Emulator; `BLOCKED` on physical handset where package is absent)**:
  - Live `Update Telegram` offer appeared from Telegram backend on `v13.4.4 (74079)`.
  - Telemetry proved standalone APK download runs on **`DC 203`** (`signed_dc=203`, `proto=0xDDDDDDDD`).
  - On `C-default` (WS/80 OFF) where CF TLS/443 times out, `DC 203` stayed honestly on `family_cooling` (`Downloading… 0%`, never disabling TLS or auto-enabling WS/80).
  - On `C-ws80` (`4317b83` with user-opted-in Wi-Fi WS/80), `DC 203` pinned in **`649 ms`** (`kind=CfWss secure=false dc=203`), downloaded the entire **`98,112,194 B`** APK (`stage=close dc=203 down_bytes=98352991 duration_ms=82788 down_bps=1188009`, SHA-256 `aea96bd8cbd9149009215cace1f98665e52b7d46967ca2e1a29e57967a241520`, matching live `telegram.org/dl/android/apk` to the exact byte) in ~53 s with `0` drops, and tapping `Update Now` launched **`com.google.android.packageinstaller/com.android.packageinstaller.PackageInstallerActivity`** (`Do you want to install an update to this existing application?`).
- **Physical Android 13 Extended Round 3 Field Acceptance (`4317b83`, `D73E4462...5BA5B5`, 67-minute live run `16:59:46–18:06:34`, `18,498` lossless logcat lines via 8 MiB ring buffer, strictly separated from emulator)**: **`PASS` (with documented non-WS/80 DC 1/5/203 ISP behavior)**:
  - **Install, provenance & uptime**: On-device `base.apk` SHA-256 matched `D73E4462...5BA5B5` byte-for-byte; `dev.wendercurent.tgws` (`v1.1.0`) and `org.telegram.messenger` untouched; `0` `adb reverse`; persistent `PID 26461` across full 67 min (`0` crashes, `0` restarts in `rustdev`; earlier `16:43` log timestamp was an unrelated system entry); `TOTAL PSS 148,001 KiB`, `Native Heap 8,048 KiB` (down from `13,236 KiB` startup); CPU `3.1%`; total real closed-session traffic **`↑23.48 MB ↓123.56 MB` (`147.04 MB`)**; `0` `pool_stale`, `0` `relay_init_failed`, `0` `upstream_write_timeout`, `0` `first_response_timeout`.
  - **Wi-Fi, WS/80 OFF (`gen=3`, 15 min, cleared media cache)**: `DirectWss` `DC 2 / -2 / -4` passed **`100%`** (`73/73` pinned, `19/19` `media_diag` OK, `first_resp_med = 82 ms`, `WsPool 66 hit / 7 miss / 0 stale = 90.4%`). Owner observed avatar/icon/media stalls in some chats without WS/80; logs proved 100% of exhausted sessions on `gen=3` were **DC 1 (`843×`), DC 203 (`191×`), and DC 5 (`27×`)** (which have no `DirectWss` IP and hit Cloudflare TLS/443 timeouts on this ISP; because `DC 2` remained working, `Ws80SuggestionPolicy`'s all-routes-failed Wi-Fi banner intentionally did not fire).
  - **Wi-Fi, opt-in Wi-Fi WS/80 ON (`gen=4`)**: `DC 2 / -2 / -4` stayed encrypted on `DirectWss` (`43 pool hits / 0 stales`, `first_resp_med = 98 ms`), while `DC 1 / 5 / 203` connected cleanly via opted-in `CfWs80` (`↑4.08 MB ↓26.14 MB`, owner reported fast/stable media and icons).
  - **Mobile LTE (`gen=6` WS/80 OFF -> `gen=7` opt-in Cellular WS/80 ON, 46 min + Wi-Fi↔LTE handover)**: `gen=6` cleanly bounded TLS timeouts; `gen=7` delivered **`286` sessions, `0` `routes_exhausted`, `↑18.94 MB ↓95.92 MB` (`114.86 MB`, `85.54 MB` media downstream), `first_resp_med = 259 ms`**; initial handover `-404` burst on `dc=-2/-4` was absorbed by the `4`-failure threshold (`4ebd816`) without false cooldowns.
- **Remaining Explicitly Accepted / Untested Scope Limitations**:
  - Physical Android API 21–23 device & physical ARM32-only device runtime: **`NOT TESTED`** (build, `minSdk=21`, 0-error Lint, and dual-ABI packaging verified; hardware unavailable).
  - Physical 16 KiB kernel page-size Android 15+ device runtime: **`NOT TESTED`** (ELF `LOAD` `p_align=0x4000` & `zipalign -P 16` verified statically).
  - Standalone `org.telegram.messenger.web` update on physical handset: **`BLOCKED`** (not installed on owner's phone; **`PASS`** on Android 11 Emulator).
  - Multi-hour background Doze / battery mAh drain soak & experimental `cf_h2_media` (opt-in OFF by default) live device soak: **`NOT TESTED`**.
  - Minor audit edge-case in `src/cfproxy.rs:1381` (`resolve_doh_classified` racing OS `lookup_host` on `Proceed` `WsError::Tcp(_)`): documented for optional targeted fix vs shipping exact Round 3 tested native `.so`.
- **Release Gate Verdict (`tgws-release-gate` for `4317b83` native / `a676149` fallback checkpoint)**: **`READY WITH LIMITATIONS`** (preserved intact outside Git in `backup-4317b83-a676149/SHA256SUMS-4317b83.txt` after 67-minute `147.04 MB` physical Android 13 Wi-Fi/LTE Extended Round 3 acceptance).

### Round 4 Pre-Flight: DoH Fallback Fix (`3ac56a1`), Automated Audit & Emulator Control Suite (`3ac56a1` vs `4317b83`)
- **Owner Decision**: Selected Option B — fix the `cfproxy.rs:1308–1384` DoH fallback edge-case atomically before `v1.2.0` while preserving verified `4317b83` (`a676149`) artifacts as a fallback checkpoint.
- **Root Cause & Atomic Fix (`3ac56a1` — `src/ws.rs`, `src/cfproxy.rs`, TDD Red -> Green)**:
  - *TDD RED*: Added `cf_connect_proceed_tcp_failure_enforces_single_phase_budget_and_blocks_duplicate_ip`, reproducing `0.93 s` total dial time exceeding the `600 ms` single-phase budget on `a676149`.
  - *Fix*:
    - Added internal `DialRequest<'_>` and `ws_connect_cf_with_failed_ips(...) -> (Result<RawWebSocket, WsError>, Vec<IpAddr>)` in `src/ws.rs`, recording every canonicalized failed peer IP (`ip.to_canonical()`, deduplicated) across `connect_addresses` and `CfTlsFallback` full-SNI TCP redial failures.
    - Generalized `excluded` to `&[IpAddr]` with canonical `ip_is_excluded` matching (`IPv4`, `IPv6`, `::ffff:a.b.c.d` <-> `a.b.c.d`).
    - Removed dead OS `tokio::net::lookup_host` race and `pick_preferred_ip` from `resolve_doh_with_endpoints`, making `resolve_doh_only_classified` strictly DoH-only by construction (verified by unit test on `"localhost"` never resolving via OS DNS).
    - Enforced strict single-phase total timeout budget (`started = Instant::now()`, `remaining = timeout.saturating_sub(started.elapsed())`, skipping alternate if `< 100 ms`) in both `cf_connect_proceed_with` and `connect_resolved_cf`, with defense-in-depth `public_fallback_ip` + `!ip_is_excluded` check before redialing, preserving epoch-fencing, `network_changed(epoch)` cancellation, `JoinSet` cleanup, and strict `rustls` + `webpki_roots` TLS validation.
- **Automated Verification & Dual-ABI Provenance (`3ac56a1`)**:
  - Rust `cargo test --locked --offline --lib cfproxy::rate_limit_tests:: -- --test-threads=1`: **`PASS`** (`20 passed; 0 failed`).
  - Rust `cargo test --locked --offline --lib -- --test-threads=1`: **`PASS`** (`168 passed; 0 failed; 12 ignored`).
  - Rust ignored regressions: `sticky_listener_pins_one_init_and_rejects_cross_epoch_upgrade` **`PASS`** (`0.90 s`); `cold_warm_idle_matrix` (`TGWS_IDLE_SECONDS=5`) **`PASS`** (`pool=4 concurrent_20: 20/20 valid, median 15 ms, max 27 ms`).
  - Rust `cargo clippy --locked --offline --all-targets`: **`PASS`** (`0` new warnings; exact 25 pre-existing: 16 lib + 9 test).
  - Android JVM `:app:testArm64DebugUnitTest`: **`PASS`**; Android Lint `:app:lintArm64Debug`: **`PASS`** (`0 errors`, `105` pre-existing warnings, `minSdk = 21`, zero suppressions).
  - **Dual-ABI `.so` & Debug APK provenance (`3ac56a1`, `minSdk=21`, `targetSdk=35`, `versionCode=1251`, `zipalign -c -P 16 4` OK, `arm64-v8a` ELF all 4 `LOAD` segments `0x4000`, all embedded `.so` SHA-256 verified)**:
    - `arm64-v8a/libtgwsproxy.so` (`2,605,696` B): `12B53E3FC7DBA7191608DB797C31AA428B147ABB12A68DFBBD02ABC511472EB0`
    - `armeabi-v7a/libtgwsproxy.so` (`1,752,196` B): `231D59B0227FCB67C5E0F350C1EC61A65C57577A42A33516815FFDB0282AE58D`
    - `app-arm64-debug.apk` (`20,880,963` B): `74711C940DB5F0926CE03B27D1715B5863FEE59C719DFBFA89B12C11F1154A06`
    - `app-arm32-debug.apk` (`20,188,161` B): `B64BAD99D71EE856B70EDEF3192624AEDA3D630C4502546F5ACD077357D18D73`
    - `app-universal-debug.apk` (`22,049,661` B): `3B1EE179823A393626D6701765194654461095CC6988EB4EA63F54408210DED7`
- **Emulator Control Suite (`3ac56a1` vs `4317b83`, Android 11 API 30 `TGWS-Test-Android`, on-device `base.apk` SHA-256 `74711C94...54A06`, strictly separated from physical Android 13)**: **`PASS`** (zero regressions, zero useless DNS/TCP duplicate retries):
  - **Synthetic `MtprotoBench` (`39` trials, true medians)**:
    - `C5-3ac56a1-default` (WS/80 OFF): `0` `WS pool refill failed`, `pool hit=19 / miss=3 / stale=0`; cold Direct `4/4` true median **`102.5 ms`** (`237/103/102/97 ms`, vs `C3 4317b83` `92.0 ms`); `repeat5_dc2` **`90 ms`** (`5/5`), `repeat5_dc-2` **`91 ms`** (`5/5`); `burst8` `5/6` Direct (`1` transient WAN/SLIRP SYN timeout on `ordinal=32` `149.154.167.220:443`, cleanly aborted via `client_eof_during_dial` with `0` duplicate DNS/TCP retries); `post_idle_40s` Direct `2/2` (`128 / 407 ms`); `Native Heap 17,060 KiB`, `TOTAL PSS 142,129 KiB`.
    - `C6-3ac56a1-ws80` (opt-in Wi-Fi WS/80 ON): **`39/39` (100%)** across all 7 DCs (`cold 7/7`, `repeat5 20/20`, `burst8 8/8` true median `319.5 ms` / `0` stalls, `post_idle_40s 4/4` with `DC 2 116 ms`, `DC -2 88 ms`, `DC 1 535 ms`, `DC 203 716 ms`, `0` `WS pool refill failed`, `pool hit=20 / miss=2 / stale=0`, `Native Heap 15,312 KiB`, `TOTAL PSS 136,830 KiB`).
  - **Real Telegram (`tgm5`, `org.telegram.messenger.web` v13.4.4, unique non-deduplicated payloads, parallel uncached `2 MiB + 15 MiB` downloads with verified `SHA-256`)**:
    - `tgm5-C-3ac56a1-default` (WS/80 OFF): proxy `WsPool` **`35 hit / 6 miss / 0 stale`** (`hit_med = 7.0 ms`), `pin_med = 18.5 ms`, `first_downstream_payload` (`n=40`) true median **`129.5 ms`** (`min 74 ms`), `cf_dns = 1`, `cf_tcp_fail = 0`, `client_eof down=0 = 0`, `err_404 = 0`, `upstream_write_timeout = 0`, `0` crashes (`акт:1 | ws:46 | ош:3 | ↑48.8MB ↓28.8MB`, `Native Heap 16,580 KiB`, `TOTAL PSS 148,839 KiB`); UI wall-clock: cold start `4,664 ms`, gallery `8,349 ms`, `2 MiB` upload `9,374 ms`, `15 MiB` upload `28,435 ms`, parallel uncached downloads `2 MiB 1,312 ms` (`SHA-256 OK`) + `15 MiB 11,196 ms` (`SHA-256 OK`), `60 s` post-idle `3,806 ms`.
    - `tgm5-C-3ac56a1-ws80` (opt-in Wi-Fi WS/80 ON): proxy `WsPool` **`36 hit / 5 miss / 0 stale`** (`hit_med = 7.0 ms`), `pin_med = 20.5 ms` (vs `47.0 ms` in `tgm4`), `first_downstream_payload` (`n=46`) true median **`120.0 ms`** (`min 51 ms`), **`cf_dns = 5` (vs `10` in `tgm4`), `cf_tcp_fail = 0`, `cf_tls_fail = 0`, `routes_exhausted = 0`, `refill_fail = 0`, `client_eof down=0 = 0`, `err_404 = 0`, `upstream_write_timeout = 0`, `0` crashes** (`акт:5 | ws:49 | cf:7 | ош:2 | ↑49.4MB ↓29.1MB`, `Native Heap 16,148 KiB`, `TOTAL PSS 148,593 KiB`); UI wall-clock: cold start `5,254 ms`, gallery `8,381 ms`, `2 MiB` upload `8,012 ms`, `15 MiB` upload `27,712 ms`, parallel uncached downloads `2 MiB 1,257 ms` (`SHA-256 OK`) + `15 MiB 11,172 ms` (`SHA-256 OK`), `60 s` post-idle `3,749 ms`.
- **Post-`v1.2.0` Future Research Backlog (explicitly deferred; not started pre-release)**:
  1. Multi-run statistical study of `2 MiB` upload variance (fresh dial vs warm `WsPool` checkout under concurrent upload burst).
  2. Partial-DC unavailability diagnostics (when `DC 2` works via `DirectWss` while `DC 1 / 5 / 203` fail CF TLS/443).
  3. Clearer Wi-Fi WS/80 opt-in explanation/hint for partial-DC ISP TLS blocking (strictly opt-in; never auto-enable WS/80).
  4. Background traffic & active-slot rotation overhead optimization.
  5. Multi-hour background Doze / battery drain soak measurement.
- **Physical Android 13 Round 4 Control Verification (`3ac56a1`, `74711C94...54A06`, `20:16–20:31`, `8,416` lossless logcat lines via 8 MiB ring buffer, strictly separated from emulator)**: **`PASS` (zero regressions vs `4317b83`; single-phase DoH/TCP budget proven live on Wi-Fi & LTE)**:
  - **Install, provenance & uptime**: Installed over `com.amurcanov.tgwsproxy.rustdev` preserving data with owner consent; on-device `base.apk` SHA-256 matched `74711C94...54A06` byte-for-byte; `dev.wendercurent.tgws` (`v1.1.0`) and `org.telegram.messenger` untouched; `0` `adb reverse`; cold launch `2,548 ms`; single persistent **`PID 9846`** (`0` crashes, `0` restarts); `Native Heap 12,556 KiB` (down from `21,808 KiB` startup), `TOTAL PSS 152,990 KiB`; total closed-session traffic **`↑12.14 MB ↓43.73 MB` (`55.87 MB`)**, `166` pinned sessions; **`0` `relay_init_failed`, `0` `upstream_write_timeout`, `0` `invalid_envelope`, `0` `client_eof down=0`** (`24` `-404` responses cleanly handled without `InvalidEnvelope`).
  - **Wi-Fi, WS/80 OFF (`ep2`, `20:17:39–20:23:48`)**: `DirectWss` `DC 2 / DC 4` passed **`53/53`** (`WsPool 41 hit / 12 miss / 0 stale = 77.4%`, `first_downstream_payload` true median **`87.0 ms`**, `↑8.79 MB ↓36.91 MB`). A single channel-forwarded video around `20:22` stayed stalled with WS/80 OFF: telemetry confirmed 100% of exhausted sessions in `20:20–20:23` were **`DC 1` (`226×`) and `DC 203` (`151×`)** (no `DirectWss` IP; ISP blocks Cloudflare TLS/443 when WS/80 is OFF).
  - **Live verification of `3ac56a1` single-phase dial budget**: On Wi-Fi (`ep2 ordinal=147`, `DC 1`) and LTE (`ep6 ordinal=43` `DC 5`, `ordinal=49` `DC 2`), `CfWss` `tcp_connect outcome=timeout` exited cleanly at `4,006–4,051 ms` (never doubling to `8 s` or retrying failed IPs), and on LTE immediately advanced to candidate 2 (`53–69 ms` TCP connect -> `HTTP 101` -> `ProtocolResponse` `273–449 ms`).
  - **Wi-Fi → LTE handover (`ep3–ep6`, `20:23:52–20:25:53`) & Wi-Fi opt-in WS/80 + post-idle (`ep7`, `20:25:53–20:31:31`)**: `ep3` passive `check_idle()` evicted stale Wi-Fi sockets immediately (`1` `pool_stale` on disconnect); LTE `ep6` pinned `43/43` via `CfWs80` (`DC 1/2/4/5`, `0` `routes_exhausted`, `first_downstream_payload` true median `268.5 ms`); Wi-Fi opt-in WS/80 `ep7` pinned `56/56` (`44 DirectWss` encrypted + `12 CfWs80` for `DC 1/203`, `0` `routes_exhausted`, `WsPool 35 hit / 9 miss / 0 stale`, `first_downstream_payload` true median **`100.0 ms`**); post-idle messages and round videos at `20:29` succeeded cleanly (`WsPool` `5–6 ms` hits).
- **Release Gate Verdict (`tgws-release-gate` for `3ac56a1` on `fix/media-cold-start`)**: **`READY WITH LIMITATIONS`** (all automated Rust/Clippy/JVM/0-error Android Lint gates, dual-ABI 16 KiB provenance, Emulator control suite, and Physical Android 13 Round 4 control verification **`PASS`**).

### Stage 4: Local `release/v1.2.0` Integration & Signed Production Release Gate (`versionName = 1.2.0`, `versionCode = 1252`)
- **Git Integration (local only; NO `git push`, tag, or GitHub release publish)**:
  - Branched `release/v1.2.0` cleanly from `fix/media-cold-start` (`9d4c20f`), keeping `fix/media-cold-start`, all other worktrees, and `feat/calls` untouched.
  - Merged real `origin/main` (`575f56c`, 1-line `README.md` link commit) with `--no-ff` (`e6d8acd`): verified `575f56c` and tag `v1.1.0` (`6080a46`) are direct ancestors of `release/v1.2.0`, and unrelated upstream `main` (`540e588`) is NOT in history.
  - Zero Rust source changes since tested `3ac56a1` (`git diff 3ac56a1..HEAD -- src/ Cargo.toml Cargo.lock` = `0` lines).
  - Bumped `versionNameDefault = "1.2.0"` and `versionCodeDefault = 1252` in `app/build.gradle.kts`; updated `README.md`, `CHANGELOG.md`, and `docs/releases/v1.2.0/RELEASE_NOTES_{RU,EN}.md`.
- **Automated Gates on `release/v1.2.0`**:
  - Android JVM `:app:testArm64DebugUnitTest` & Android Lint `:app:lintArm64Debug` (`0 errors`): **`PASS`**.
  - R8 release assembly + `lintVitalArm64Release`, `lintVitalArm32Release`, `lintVitalUniversalRelease`: **`PASS`**.
- **Signed Production APK Provenance (`dev.wendercurent.tgws`, `1.2.0 / 1252`, `minSdk=21`, `targetSdk=35`, `debuggable=False`, `zipalign -c -P 16 4 = True`, `apksigner v1+v2+v3 = True`, staged outside Git in `<workspace>\release-v1.2.0\SHA256SUMS.txt`)**:
  - **Signer certificate SHA-256**: `45696cd175178d3c16856b36621ddad9fd0e3a6c6b2b59435e2d4ea022811259` — exact match with published `v1.1.0` (`dev.wendercurent.tgws`).
  - **Embedded native `.so` SHA-256**: exact match with verified `3ac56a1` (`arm64-v8a` `12B53E3F...72EB0`, `armeabi-v7a` `231D59B0...AE58D`).
  - `proxy-arm64-v8a-release.apk` (`4,334,276` B): `65349f3162d0eaf3ee24a6f3e9722663a46ef7af9f06a6a2e6034c1756770f39`
  - `proxy-armeabi-v7a-release.apk` (`4,007,722` B): `dd69b08776a663fec1da76de348eb3d767c8c264af38deeb7a6b5929a7fd6bb5`
  - `proxy-universal-release.apk` (`5,481,393` B): `5c29de3cade32551a4bf69274cfb7ae40565cd34c90bc3faed5ff6224b408cc8`
  - Zero debug tools, secrets, keystores, or `local.properties` inside APKs or Git.
- **In-Place `v1.1.0 -> v1.2.0` Production Upgrade & Built-in Updater Check on Android 11 Emulator (`emulator-5554`; physical phone production `dev.wendercurent.tgws` untouched)**: **`PASS`**:
  - Upgraded published GitHub `v1.1.0` (`1251`) to signed `proxy-arm64-v8a-release.apk` (`1252`) in-place preserving data (`firstInstallTime` preserved, `base.apk` SHA-256 `65349F31...770F39` exact match, cold launch `867 ms`, `TOTAL PSS 73,155 KiB`, `Native Heap 15,928 KiB`, `0` crashes).
  - Built-in app update check in `Информация` (`Проверить обновления`): live HTTPS check succeeded (`У вас установлена актуальная версия.`, timestamp updated to `07.12.2026 20:47`, `0` crashes).
  - Signed production `MtprotoBench` smoke (default WS/80 OFF): `cold Direct 4/4` (`96.5 ms` true median), `repeat5 DC 2/DC -2 10/10`, `burst8 Direct 6/6` (`105.0 ms` true median, `0` stalls), `post_idle Direct 2/2` (`87 / 95 ms`), `0` crashes.
- **Final Release Gate Verdict (`tgws-release-gate` for `release/v1.2.0`)**: **`READY WITH LIMITATIONS`** (all automated, provenance, signing, upgrade, emulator, and physical Android 13 Round 3 + Round 4 gates **`PASS`**; remaining hardware/scope limitations explicitly documented in `README.md`, `CHANGELOG.md`, and RU/EN Release Notes. **Awaiting separate owner approval before any `git push`, tag, GitHub Release publication, or physical phone production install.**)
