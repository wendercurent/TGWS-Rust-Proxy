---
name: tgws-device-testing
description: "Runs real-device functional verification of TGWS Rust Proxy with Telegram, media, Wi-Fi, LTE, handover, background operation and standalone app updates. Use for any user-facing fix or release claim."
---

# Physical Android gate

Use tgws-workspace-safety. ADB control may run on a PC, but traffic must originate from the physical Android device over the designated network. Never infer Android success from host probes, fixtures, UI launch or resPQ.

## Before testing
- Verify candidate commit and exact installed debug APK identity, package, native binary and ABI. Use adb devices -l locally; select the authorized device explicitly. Confirm active default network type and validated state via Android connectivity diagnostics. Record API level, Wi-Fi/cellular, operator label if owner approves, no VPN/host routing unless specifically testing that condition, and network generation. Do not export identifiers, addresses, tokens, messages or raw screenshots from private chats.
- Ask owner for consent to start/stop the debug proxy, temporarily select its local endpoint in Telegram and switch Wi-Fi/mobile data. Do not modify production or Telegram data. Restore original settings after testing. Use a dedicated test chat and synthetic nonprivate files; use a consenting test account/peer for two-way messages.
- Capture redacted app-specific diagnostics, timestamps and connection counters. UI tree or screenshots only from explicitly authorized test screens; no account or private chat contents in artifacts.

## Scenarios
1. On Wi-Fi, actual send/receive, uncached photos, video stream and complete download, voice note, round video, upload/download synthetic files (10/50/100 MiB where data allowance permits), and concurrent transfers. Verify completion and byte count/hash when feasible. Repeat on actual cellular after owner switches Wi-Fi off; confirm active route and network epoch, not just cellular enabled.
2. Compare candidate vs baseline on the same handset, client, network, settings and workload; alternate order where feasible and distinguish cold/warm caches. Repeat key scenarios at least three times; use fresh test content. Record success count, elapsed time, retries, chosen transport, failure stage, and restoration time. Respect owner data budget and stop on unintended changes.
3. During a test transfer, with consent switch Wi-Fi to LTE and back, and test WAN loss/recovery, idle, locked screen, foreground service. Exercise a second test account only if available and authorized. Report battery/traffic as measured or NOT TESTED; short smoke does not establish battery efficiency.
4. Standalone update: verify the official installed package, current version, and actual available update offer. Trace detection, Document/URL path, download completion, and installer handoff. Installation only with owner consent. Do not install/downgrade Telegram or access private data just to produce a passing test. If no eligible client or offer, BLOCKED/NOT TESTED. Do not attribute the original bug to DC 203 without evidence.

## Output
For every scenario: SHA, device/network role (no identifiers), attempt count, evidence path, observed outcome PASS/FAIL/PARTIAL/NOT TESTED/BLOCKED. Smoke PASS is scoped to launch only. If owner interaction is needed, request the specific action and give an executable next step; do not pretend to monitor asynchronously. Continue independent checks while blocked. Never mark an unexecuted scenario PASS.
