# Out of scope

What Demi deliberately won't do, by the owner's decision. Don't build these, or design around them, without asking the owner first. "Later" ideas that are still wanted are in [ROADMAP](ROADMAP.md); how Demi is built is in [DESIGN](DESIGN.md).

## Product boundaries

- **Being a harness.** No agent loop, provider client, tool implementation, prompt/context management or compaction. Pi, Claude Code and harness extensions own those (DESIGN §1).
- **Other users.** Demi is for personal use only. It is not for teams, makes no sandbox or security claims, and agents run with the owner's authority.
- **Windows.** Also no hand-written OS-specific code paths. Linux and macOS go through cross-Unix crates.
- **CI.** The owner's real-Mac check is the only macOS evidence.
- **Adopting sessions Demi didn't start.** Demi resumes only its own sessions.
- **Git-only repos.** Workspaces are jj only. An isolated dispatch into a repo without jj fails (2026-11-07, withdrawing the earlier plan to offer `jj git init --colocate` or use git worktrees).
- **Landing work by itself.** Demi has no land or merge action. Only the owner merges into trunk. A director integrates worker changes with jj only when the owner explicitly asks.
- **Automatic recovery.** No automatic resume, replay of recorded commands, or switching harness or account on a rate limit. A rate-limited agent stops; it is not queued.

## Process and integration

- **Service-manager units** (systemd, launchd), Linux-only escape wrappers (`systemd-run`), and survival tricks like `loginctl enable-linger`. The risk that agents die with the terminal's unit is accepted.
- **Version gates.** No refusing, or warning about, untested harness versions, and no shim version check.
- **Demi code in harness extensions** other than `demi-bridge`. No `/vibe` guard or self-disable code in the owner's extensions, and no upstream PR for `rpiv-ask-user-question` (it works as sequential dialogs).
- **Claude Code extras.** No trust setup command, and no routing of Claude's `WorktreeCreate` hooks to jj.
- **Launch profiles** (removed 2026-11-03). Dispatch takes model, thinking, tools, MCP and workspace directly; config fills in `[defaults]`.
- **Skill scoping.** Harnesses discover skills themselves.
- **A default depth limit.** `[limits] max_depth` exists but is unset.
- **Session tracing.** No session-trace hook and no detection of session drift.

## Attach

- **Live co-attach and PTY previews.** Attach is a single-writer handoff.
- **A live transcript while attached.** It is paused and catches up on exit.
- **Switching sessions while attached.**

## TUI

- **Dispatch from the TUI.** The director dispatches (2026-11-07).
- **Expand-all tool rows and a global thinking toggle** (2026-11-07).
- **A model-cycling key** (2026-11-07). The model picker stays.
- **Input history kept across TUI restarts** (2026-11-07).
- **`!` shell commands** in the input.
- **Readline-style ctrl keys** in the input.
- **Editor keys** `0`/`$`, and `f`/`t`/`A`/`I`/`p`. Helix is the spec otherwise.

## Engineering

- **Vendored code.** Rendering uses pinned crates.
- **Machinery for niche, unobserved races or crash windows.** Fix observed or reproduced failures that matter to the owner; otherwise document the limit.
