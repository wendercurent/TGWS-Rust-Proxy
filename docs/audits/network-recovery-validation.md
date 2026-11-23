# Network Recovery & Audit Remediation Validation

- **Repository:** `wendercurent/TGWS-Rust-Proxy`
- **Branch:** `fix/proxy-stability`
- **Baseline:** `origin/main` (`a6f66f4`), pre-remediation HEAD `452b47a`
- **Validated HEAD (code commits):** `b2b6ec8`

---

## 1. Root Cause Analysis of TECNO Wi-Fi Incident (`18:45:28` – `18:53:04`)

In the previous TECNO field log, Wi-Fi remained `VALIDATED` while 1,226 `CF/WSS` and 1,222 `CF/WS80` DNS failures occurred over ~6 minutes, CPU spiked to ~179%, and no new MTProto sessions confirmed `resPQ` until manual restart.

### Proven Code-Level Causes (`src/cfproxy.rs`, `src/routing.rs`)
1. **Unbounded per-failure `reqwest::Client::builder().build()`:** Every failed DNS resolution in `resolve_doh()` constructed a brand-new `reqwest::Client` (fresh TLS root store + connection pool) and spawned 5 concurrent tasks.
2. **Hostname-only DoH fallback:** All 4 DoH endpoints (`cloudflare-dns.com`, `dns.google`, `dns.quad9.net`, `doh.opendns.com`) required working system DNS to resolve their own hostnames, guaranteeing cascading failure whenever system DNS stalled.
3. **No DNS negative cache or global outage gate:** Hundreds of concurrent Telegram reconnect attempts independently hammered DNS with zero shared backoff or singleflight admission.
4. **Long DNS circuit-breaker backoff:** `FailureClass::Dns` shared the 64-second exponential breaker ceiling in `src/routing.rs`, prolonging recovery well past 30 seconds after DNS returned.

---

## 2. Implemented DNS Recovery Architecture (`ad1abda`)

- **Explicit error taxonomy (`DnsErrorKind`):** Distinguishes `SystemResolver`, `DohFallback`, `NxDomain`, `ServFail`, `Timeout`, `NoPublicIp`, and `NegativeCached` (separate from TCP/TLS errors).
- **Shared DoH client (`DOH_CLIENT: Lazy<Option<reqwest::Client>>`):** Built once per process, eliminating CPU/memory churn during outages.
- **IP-literal DoH fallback (`1.1.1.1`, `8.8.8.8`):** Works even when system DNS is completely unavailable, alongside hostname-based DoH endpoints.
- **Epoch-scoped `DnsRecoveryState`:**
  - Positive cache (capped at 128 entries, TTL 120s, epoch-fenced).
  - Per-host negative cache with bounded backoff (`2s`..`15s`).
  - Global DNS outage gate (`3s`..`15s`, triggered after 3 consecutive failures) with **single half-open probe** protected by RAII `DnsProbeGuard` (dropped on cancellation/timeout).
  - Automatic cleanup on network epoch change (`prune_dns_state` via async `epoch_rx` worker).
- **Recovery budget calculation (target <= 30s without restart):**
  - Max global DNS outage gate backoff = `15s`.
  - Max `FailureClass::Dns` family breaker backoff in `src/routing.rs` = `15s`.
  - Once DNS recovers, the next half-open probe fires within `<= 15s` and clears both the outage gate and host negative cache immediately; total time to confirmed MTProto `resPQ` without service restart is bounded by `<= 15s + RTT` (well within the 30s target).

---

## 3. Stress & Recovery Test Parameters and Results

### 3.1. DNS Outage Storm & Auto-Recovery (`cfproxy::rate_limit_tests::dns_outage_bounds_reconnect_storm_and_recovers_within_30s_without_restart`)
- **Scenario:** 120 rapid concurrent reconnect attempts across multiple CF hosts during a simulated total DNS outage on a single `VALIDATED` Wi-Fi epoch, followed by DNS restoration without restarting the service.
- **Observed results:**
  - Actual upstream DNS attempts bounded to **3** (remaining **117** short-circuited via negative cache / global outage gate in O(1) without spawning DoH tasks or allocating `reqwest::Client`).
  - Global outage gate backoff strictly bounded to `<= 15s`.
  - During cooldown expiry, **exactly 1** half-open probe admitted; concurrent callers remain gated.
  - Cancelled half-open probe immediately releases its permit via `DnsProbeGuard`.
  - Upon DNS recovery (simulated `t + 16s`), the very next probe succeeds, clears the outage gate, caches the resolved IP, and allows subsequent MTProto sessions to proceed without service restart (recovery well under 30s).
  - Cache memory remains strictly bounded (`<= 128` entries); advancing to a new network epoch immediately clears stale epoch entries so results from different epochs never mix.

### 3.2. Wi-Fi WS/80 Cold vs Warm Latency (`proxy::route_policy_tests::wifi_ws80_cold_tls_timeout_then_warm_priority_returns_full_res_pq`)
- **Cold connection (TLS timeout -> WS/80 -> full `resPQ`):** TLS/443 attempted once (simulated 250ms timeout), fell back to WS/80, validated complete MTProto `resPQ` (`>= 220ms`).
- **Warm connection (exact same `(endpoint, signed DC, role, epoch)`):** Skipped failing TLS/443 (`tls_attempts` stayed `1`), connected directly via WS/80, validated complete MTProto `resPQ` (`< 150ms`, total test runtime `0.26s`).
- **Isolation verified:** Opt-in OFF keeps DirectWss first; `Reachable`/HTTP 101 alone never promotes WS/80; DC2 WS/80 proof never leaks to DC4; network epoch change resets priority; periodic background TLS probe rate-limited to 120s.

### 3.3. HTTP/2 Stream Leak, Epoch Fencing, 429 Isolation & Fast Fallback (`cf_h2::tests::*`)
- **Stream leak (`h2_128_sequential_and_parallel_posts_release_send_streams_without_leak_or_spurious_reset`):** Local H2 server configured with `max_concurrent_streams(16)`; **128 sequential POSTs + 32 parallel POSTs = 160 POSTs** completed cleanly with **0 leaked streams**, **0 spurious `RST_STREAM`**, and 100% semaphore permit return (`LANE_MAX_REQUESTS = 32`, `LANE_MAX_BYTES = 16 MiB`, `active_sessions = 0`).
- **Epoch fencing (`h2_pool_epoch_fencing_and_prune_identity_recheck`):** Stale `evict_stale_epoch(N)` and `open_host(N)` cannot delete or overwrite epoch `N+1` slots; contended `slot.lock()` exits promptly on cancellation.
- **429 isolation (`h2_429_is_isolated_from_cf_websocket_cooldown`):** H2 HTTP 429 cools only `H2Pool.domain_health`; `cfproxy_429_cooldown_remaining` remains `0s` for CF WebSocket (`WSS/443` and `WS/80`).
- **Fast fallback & protocol checks (`h2_negative_cache_fast_skips_and_allows_single_half_open_probe`, `h2_rejects_head_ok_post_error_html_body_invalid_body_and_transport_error`, `h2_bounded_replay_and_out_of_order_responses`):** Total open budget `4s`; negative-cached H2 domains fast-skip; single half-open probe; rejects `POST 500`, `text/html`, unaligned body, `-404` transport error; arbitrary 20-byte body does NOT set `protocol_response_verified = true`.

### 3.4. Lifecycle & Diagnostics (`lifecycle_tests::*`, `routing::tests::*`)
- **`notify_default_network_state_never_blocks_when_h2_pool_mutex_is_held`:** Holding `GLOBAL_H2_POOL` mutex on another thread while calling `NotifyDefaultNetworkState` completes in `< 50ms` (PASS).
- **`auto_eligible_requires_same_context_responses_not_summed_across_dcs`:** 1 response on DC1 + 1 response on DC2 yields `verified_responses == 2` and `auto_eligible == false`; 2 sustained responses on the same `(endpoint, signed DC, role, transport, epoch)` yields `auto_eligible == true` (PASS).

---

## 4. Remaining Limitations & Live Device Status

1. **Physical device (`<device-serial>`):** TECNO was detected via `adb devices`, but per project safety rules the installed proxy and user Telegram accounts were **not** modified or tested without user participation.
2. **Pre-existing warnings:** `cargo clippy --all-targets` exits `0` with 26 lib / 35 test warnings (pre-existing style lints + 3 test-only `dead_code` helpers); none were suppressed.
3. **Branch hygiene:** `main` and `feat/calls` were untouched; no merge, push, or release was performed; untracked audit files were preserved.
