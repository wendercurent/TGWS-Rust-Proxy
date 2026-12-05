---
name: tgws-regression-audit
description: "Independently audits TGWS Rust/Kotlin changes, Git diffs, reproducible regression tests and benchmarks. Use before editing known defects or reviewing a merge candidate."
---

# Independent regression audit

Read TGWS-INDEPENDENT-AUDIT.md if available, AGENTS.md and WORKLOG.md. Treat their claims as leads, not proof. Verify current Git state with tgws-workspace-safety. Historical baseline 16f3ad3, candidate 7a886ff, public release v1.1.0 source 6080a46; verify these refs before use. The release comparison is broader than the last 14 commits.

1. Reproduce each reported issue with a minimal failing test before the fix where possible. Record file/line, commit, invariant and actual observed failure. Do not blindly fix hypotheses. Work in a separate branch, one logical fix per commit. Keep successful CDN mapping and parallelism behavior unless evidence requires adjustment.
2. P0 audit IDs: R7 SNI mode policy, R1 routing scope, R2 Busy/family budget, R5 preference evidence (especially late invalid framing). P1: R3 DoH epoch race, R4 DNS address invalidation and alternatives, R6 Android callback/API legacy coverage. R8/R9: benchmark evidence and padded probe. Read actual audit for details; validate applicability against HEAD.
3. Review cancellation safety, bounded resource usage, race conditions, FFI/service lifecycle, TLS/secret invariants and test isolation. No broad refactor or new dependency without a documented reason. Prefer deterministic fixtures (controlled clock/order) for races. Run baseline/candidate under identical profiles, toolchain, fixtures and repeated trials; distinguish failure rate from latency conditional on successful clients. Count accepted/closed sockets and tasks before claiming zero leaks.
4. Run relevant Rust tests, formatting check, Clippy, Android JUnit and build checks on the designated laptop or verified executor. Inventory ignored tests; explicitly label external network-dependent tests and run on the designated network. Preserve prior warnings separately from newly introduced warnings. A live probe failure on one network does not establish failure everywhere.
5. Run tgws-device-testing for real functional claims. Report independent evidence, residual risk and PASS/FAIL/NOT TESTED/BLOCKED for each item. Review the diff again; never self-certify as independent reviewer. No merge/push/release without owner authorization.
