# Agent Skills

The five TGWS skills in `.agents/skills` came from the owner-provided TGWS-Agent-Skills.zip, SHA-256 `aac8176c3a423f4eafde5b3eb6567b0171ed0c870d42451fa729d16c8ff3de22`. They matched the copy already discovered at the parent workspace. This branch carries the project copy with two small clarifications for isolated laptop builds and PARTIAL results. The archive contains Markdown only. Its instructions refer to the existing tools, with no executable hooks or extra packages.

| Source | Reviewed version and use |
| --- | --- |
| [Superpowers](https://github.com/obra/superpowers) | Installed Codex plugin 7.0.1. Reviewed upstream HEAD `22f0b463e7a5e579904dd6211a520321035526f7` and MIT license. Keep the four requested skills from the installed plugin. |
| [Android testing skills](https://github.com/skydoves/android-testing-skills) | `8665ed59643c90eb1056a256a6ddec161aa1cfa1`, Apache-2.0. Reference the ADB logcat and instrumented test instructions. ActivityScenario and physical-device procedures are relevant to lifecycle and application testing. Existing USB ADB and project skills cover the immediate workflow. |
| [Android CLI and skills](https://developer.android.com/cli) | Official Android CLI and skills documentation checked 2026-12-05. Use SDK ADB already present. The CLI installer is unnecessary for this workflow. |
| [Rust-Skills](https://github.com/adxptived/Rust-Skills) | `bd613eb85d52620b70a2d1b8d69820b79eee9992`, MIT. Reference rust-async for Tokio watch and select, cancellation, bounded waits and JoinSet. Versions in Cargo.lock and Tokio documentation determine the API. |
| [android-adb-skill](https://github.com/amit-nayar/android-adb-skill) | `70f9576863d90f787ff97b01544e8b6f058f6d5b`, MIT. The plugin delegates to an additional executable. Project USB ADB covers the approved test flow, so the wrapper was not installed or executed. |
| [OpenAI skills](https://github.com/openai/skills) | Catalog HEAD `49f948faa9258a0c61caceaf225e179651397431`. Used this installation's bundled `skill-creator` for review. The catalog was not vendored. |

The desktop session already exposed the parent workspace's five skills by name before this change. Open the fix worktree as the project and check the skill list in a fresh session to verify discovery for that worktree specifically. During the current session, use the reviewed project copies directly.
