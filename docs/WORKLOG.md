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
