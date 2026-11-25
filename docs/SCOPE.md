# Out of scope

What Demi won't do, by the owner's decision. Don't build these, or design around them, without asking the owner. Wanted ideas are in [ROADMAP](ROADMAP.md); how Demi works is in [DESIGN](DESIGN.md).

## Product

- **Being a harness:** no agent loop, provider client, tool implementation, prompt/context management or compaction (DESIGN §1).
- **Other users:** personal use only; not for teams; no sandbox or security claims; agents run with the owner's authority.
- **Windows**, and hand-written OS-specific code paths.
- **CI.** The owner's real-Mac check is the only macOS evidence.
- **Adopting sessions Demi didn't start.**
- **Git-only repos.** Workspaces are jj only; an isolated dispatch into a repo without jj fails (2026-11-07; no `jj git init --colocate` offer, no git worktrees).
- **Landing work.** No land or merge action; only the owner lands into trunk. Folding subordinate work into the original project's candidate lineage is the project lead's job, not owner integration. Demi-managed placement is not a sandbox; Demi does not constrain arbitrary shell access.
- **Automatic recovery:** no automatic resume, replay of recorded commands, or harness/account switching on a rate limit. A rate-limited agent stops; it isn't queued.

## Process and integration

- **Service-manager units** (systemd, launchd), Linux-only escape wrappers (`systemd-run`), `loginctl enable-linger`. Agents dying with the terminal's unit is accepted.
- **Version gates:** no refusing or warning about untested harness versions; no rolling adoption of old shim-managed processes.
- **Demi code in harness extensions** other than `demi-bridge`: no `/vibe` guard or self-disable code in the owner's extensions; no upstream PR for `rpiv-ask-user-question` (it works as sequential dialogs).
- **Claude Code extras:** no trust setup command; no routing of Claude's `WorktreeCreate` hooks to jj; never `claude -w`.
- **Launch profiles** (removed 2026-11-03). Dispatch takes model, thinking, tools, MCP and workspace directly; `[defaults]` fills gaps.
- **Skill scoping.** Harnesses discover skills themselves.
- **A default depth limit.** `[limits] max_depth` exists but is unset.
- **Session tracing:** no session-trace hook, no session-drift detection.

## Attach

- **Live co-attach and PTY previews.** Attach is a single-writer handoff.
- **A live transcript while attached.** It pauses and catches up on exit.
- **Switching sessions while attached.**

## TUI

- **Worker dispatch from the TUI.** The director dispatches (2026-11-07). Launching an independent top-level conversation is a separate owner action.
- **Expand-all tool rows and a global thinking toggle** (2026-11-07).
- **A model-cycling key** (2026-11-07); the model picker stays.
- **Input history across TUI restarts** (2026-11-07).
- **`!` shell commands** in the input.
- **Readline-style ctrl keys** in the input.
- **Editor keys** `0`/`$` and `f`/`t`/`A`/`I`/`p`. Otherwise Helix is the spec.

## Engineering

- **Vendored code.** Rendering uses pinned crates.
- **Machinery for niche, unobserved races or crash windows.** Fix observed or reproduced failures that matter to the owner; otherwise document the limit.
