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
