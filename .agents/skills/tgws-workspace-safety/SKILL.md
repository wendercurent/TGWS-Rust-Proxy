---
name: tgws-workspace-safety
description: "Protects TGWS Rust Proxy worktrees, Git history, build artifacts and local/SSH execution across the main PC and second laptop. Use before any project edits, builds or tests."
---

# Workspace safety

1. Read the applicable AGENTS.md and WORKLOG.md. Inventory git status, branch -avv, worktree list, HEAD, remotes and merge bases; do not print credentials. Verify the real project path before shared access. On the laptop, verify the SHA and patch identity if running tests from a separate source copy. The local branch named main may track upstream/main and have unrelated history; never infer that it is the public product main. Inspect origin/main separately; do not merge unrelated histories.
2. Preserve dirty files and existing branches, including feat/calls and production. Use a new isolated worktree from the verified candidate SHA for changes. No destructive git commands, force push, publication, signing changes, or automatic merge. Do not copy entire unrelated working trees. One writer and one build per worktree.
3. Main PC: code/audit and local USB ADB orchestration. Second laptop: host-side Cargo/JUnit/builds and external diagnostic probes on the owner's designated test network, provided toolchain/path are verified; SSH to the actual executor if necessary. Physical phone: actual Android proxy and Telegram traffic, through its own Wi-Fi or mobile network. USB ADB is control only; never use adb reverse, USB tethering, host HTTP proxy, VPN or emulator as a substitute for the phone's network. If toolchain placement differs, document it rather than silently changing the network.
4. Check APK package, version, SHA-256, ABI, embedded native library and build commit. Test package must be isolated from production, and its port must not conflict. Do not install, uninstall, clear data, switch user or change network settings on the phone without owner authorization. Use one explicit authorized device for ADB commands; do not include serial in reports. Keep secrets and absolute private paths out of tracked files.
5. Record executor, network role, SHA, artifact path and test limitations. If the required executor is unavailable, mark the corresponding test BLOCKED; continue safe work elsewhere, with explicit provenance.
