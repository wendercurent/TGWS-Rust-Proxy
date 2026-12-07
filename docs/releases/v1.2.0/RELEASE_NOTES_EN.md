# TGWS Rust Proxy v1.2.0

This release improves media reliability, parallel transfers, Wi-Fi ↔ LTE handover recovery, and WebSocket pool reuse across verified test scenarios.

### What's Improved
- **WebSocket pool & cold start**: passive idle-socket liveness probing (replacing pre-init `PING`), background replenishment and active-slot rotation, transparent redial on pooled `relay_init` write failure, `-404` media temp-key refresh handling without revoking healthy `DirectWss` routes, and `15 s` data write timeout for larger uploads.
- **Parallel transfers & CDN DC 203**: use the requested data center (removing hardcoded misrouting of unconfigured CDN DC 203 to DC 2), support up to 8 concurrent download streams with bounded local client backpressure (`30 s`), and cancel a pending route dial when the local client disconnects.
- **Cloudflare TLS, DoH & network transitions**: base-domain TLS SNI with full `kws` HTTP `Host` and strict `rustls` + `webpki_roots` certificate validation, bounded full-SNI retries and CF TLS/443 timeout backoff, isolated DoH-only fallback with canonical failed-IP exclusion and single-phase timeout budgets, per-epoch DoH clients, and immediate Android default-network transition handling.
- **Android & compatibility**: added package visibility for official standalone `org.telegram.messenger.web` and `org.telegram.messenger.beta`, added an opt-in Wi-Fi WS/80 hint when all TLS routes fail (WS/80 and `HTTP/2 Media` remain strictly opt-in and off by default), and fixed all 36 pre-existing Android Lint errors while keeping `minSdk = 21`.

### Known Limitations
- Pre-release debug builds (Wi-Fi with WS/80 off and opt-in on, LTE with opt-in Cellular WS/80, network handovers, messages, media, files, and a short background pause) and the signed production ARM64 build (`dev.wendercurent.tgws`: Wi-Fi WS/80 on/off, LTE with opt-in Cellular WS/80, and network handovers) were tested on a physical ARM64 device running Android 13. On networks that block Cloudflare TLS/443, data centers without a direct WebSocket route (such as DC 1, DC 5, or CDN DC 203) can remain unavailable while WS/80 is off — the app never disables TLS verification or enables WS/80 automatically.
- Standalone `org.telegram.messenger.web` in-app update download (DC 203 + PackageInstaller handoff) passed on Android 11 Emulator; the package is not installed on the physical test handset.
- Physical Android 5.0–6.0 (API 21–23), physical ARM32-only hardware, and physical 16 KiB kernel page-size (Android 15+) devices were not tested (builds, `minSdk = 21`, and 16 KiB ELF/ZIP alignment were verified statically).
- Experimental `HTTP/2 Media` (off by default) and multi-hour Doze/battery drain soaks were not run.
- Telegram calls are not supported.

versionCode: 1252
