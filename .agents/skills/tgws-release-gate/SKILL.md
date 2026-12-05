---
name: tgws-release-gate
description: "Evaluates release readiness of TGWS Rust Proxy using independent audit, exact APK provenance and physical Android Wi-Fi/LTE acceptance. Use before merge, release or announcing a fix."
---

# Release gate

Read tgws-workspace-safety, tgws-regression-audit and tgws-device-testing. Record candidate SHA and public product main SHA, verified common ancestor and full release diff (not only recent commits). Confirm no unrelated history or uncommitted changes will be merged. No automatic merge or publication.

Required evidence:
- P0 defects resolved with regression tests and reviewed; remaining risks explicitly accepted by owner. TLS validation and explicit WS/80 opt-in preserved, manual settings honored. Calls remain isolated.
- Rust/JUnit and applicable lint/build checks; ARM32, ARM64 and Universal APKs verified for package, versionCode/versionName, signature, alignment, ABI and embedded native SHA. State untested API/ABI devices and 16 KiB runtime limitations separately from build verification. No production key access needed for debug checks.
- Physical Android: real Telegram messages, media, synthetic large files, concurrent transfers, Wi-Fi/LTE handover and WAN recovery, idle/background, multiple accounts if available. Follow device skill and record per-network evidence. A launch is not a functional PASS.
- Standalone update must have an actual offer and completed download/installer handoff before claiming the feature fixed. No offer/client = NOT TESTED; do not advertise the fix. For a release with a narrower scope, owner must explicitly approve the limitation.
- Artifact manifest ties exact tested build to candidate; any subsequent native changes require relevant re-tests. Redact logs, keep raw private evidence local, no credentials in Git.

Verdict: NEEDS FIXES for known blocker; BLOCKED for missing mandatory evidence; READY WITH LIMITATIONS only with explicit scope/accepted limitations; READY FOR MERGE only if applicable gates pass. Release approval is separate from merge readiness. Report evidence and unresolved items; do not publish or change signing configuration.
