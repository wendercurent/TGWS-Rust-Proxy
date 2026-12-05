---
name: tgws-network-testing
description: "Diagnoses TGWS MTProto, WebSocket, TLS SNI/Host, DC/CDN, DNS/DoH, route budgets, network epochs and fallback. Use for transport bugs, route changes and operator-specific tests."
---

# Transport evidence and tests

Use tgws-workspace-safety. Classify each result: local fixture, host live probe (second laptop test network), physical Android transport probe, or Android Telegram E2E. Do not combine them. The main PC network is not representative of the target operator.

- Establish baseline/candidate SHA, same allowed endpoint, same IP/HTTP Host/path, same certificate policy, timeout, network, DC/role and test data for paired comparison. Alternate order, record attempts and failure stage (DNS/TCP/TLS/Upgrade/complete protocol frame/application). Limit probes; no unbounded scans.
- For CF SNI, compare full/base only for authorized compatible endpoints; verify the selected TLS identity with trusted CA and hostname checks in every mode. Keep security policy unchanged. Do not disable validation, introduce automatic plaintext fallback or bypass a certificate failure by silently weakening identity requirements. Keep retry time and attempt counts bounded. Track per-endpoint and per-network evidence; do not choose a universal winner from one host.
- Validate DC/role/test separation, signed DC and explicit overrides; never silently alias unknown DC to DC 2. Check exact candidate scope, fresh shared-network failures only when applicable, manual policy, cooldown recovery, local Busy vs FamilyBudget, 429/Retry-After, cancellation and fair main/media admission.
- Verify monotonic network epoch, stale cleanup, compare-and-remove DNS invalidation, bounded address alternatives, IPv4/IPv6/NAT64, time budgets and old socket/task disposal. Test late invalid frame after a valid early frame, sticky/Balancer epoch isolation and evidence revocation. Probe actual Android route separately from host route.
- A valid resPQ requires nonce and framing appropriate to padded/unpadded transport. HTTP 101, TLS handshake, resPQ and first payload do not establish authorized Telegram transfer or CDN file completion. A synthetic threshold is not a long-lived session.
- Preserve privacy, do not inspect decrypted user payload. Record sanitized metadata, attempts, failures, measured latency and provenance. Run physical Android gate before claiming an operator or user-visible fix.

Primary references: https://core.telegram.org/mtproto/mtproto-transports ; https://core.telegram.org/cdn ; https://www.rfc-editor.org/rfc/rfc6455 ; https://developer.android.com/reference/android/net/Network ; https://docs.rs/tokio/latest/tokio/macro.select.html . Verify APIs against pinned crate/SDK versions.
