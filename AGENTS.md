# Working on Demi

## Pick up a session

1. Read `STATUS.md`, then `docs/ROADMAP.md` and the active ticket(s).
2. Read `docs/ARCHITECTURE.md` and relevant ADRs before changing a boundary. Accepted ADR-0005 governs the replacement native product; older grant/approval/recovery prescriptions are legacy implementation references, not redesign requirements. `docs/BOOTSTRAP-CONTRACT.md` and `docs/LEGACY-CLI.md` describe still-shipped code, not implemented redesign features.
3. Use **jj**, not git. Inspect `jj diff -r @` first. Continue a revision only for the same task; otherwise create/describe a new revision. Use jj workspaces for overlapping parallel implementation; disjoint file ownership works for small coordinated tasks.
4. Implement a bounded ticket, test it, record evidence and unresolved limitations in `STATUS.md`. Update ticket and roadmap status together. Leave an explicit next action; do not require prior conversation history.

## Design constraints

- Target Linux and macOS only. Windows is explicitly out of scope: do not add Windows-specific implementations, compatibility branches, CI lanes or packaging. Shared Unix APIs are preferred; OS-specific branches should distinguish Linux from macOS only. Keep missing macOS capabilities fail-closed and document them rather than claiming parity. Upstream lockfile entries for unsupported targets do not imply support.
- The core must not depend on Ratatui, Rig, Wasmtime, or a specific provider. Use narrow host-neutral contracts. Keep native fallbacks.
- Agents are durable records and in-process tasks. Never spawn agent subprocesses. Native shell tools are a distinct subprocess use case under ADR-0005's ordinary OS-user authority; future MCP stdio servers remain separately configured/enabled. Do not generalize native authority to future guests or RPC.
- SQLite operations stay on the worker thread. Persist intent before external work; never hold a transaction across provider/tool/plugin/user waits. Fence results by run and generation.
- For the MVP, breaking replacement is preferred to preserving old CLI/API/database/config behavior: do not build compatibility shims, migration paths, or old-schema conversion gates. Unsupported older formats may require new disposable state, but never automatically delete user files/databases or treat old approvals/grants as new authorization. This does not relax same-version restart correctness: do not blindly replay ambiguous effects; ADR-0005 requires paused reopen and explicit new linked Retry/Stop/agent-directed recovery, preserving old uncertainty rather than resetting ledger rows or demanding manual call repair. Current legacy APIs describe shipped behavior, not target constraints. A receipt is acceptance, not completion; child mail, user input, and steering retain provenance and ordering.
- Extensions use Wasmtime components and versioned WIT, no ambient authority. Check grants on each host call. UI guests return semantic views/actions, not terminal escapes.
- Dependency reuse beats reimplementation. The archived DMI-005 Rig gate is complete and production provider fixtures replace the retired Rig spike. Rig may supply provider plumbing, never own the durable agent loop. Retain the standalone Wasmtime proof until production component tests supersede it. Avoid framework scaffolding for speculative features.
- Never describe planned security policy or pluggability as implemented. Current native Store API is trusted; same-root checks are not authenticated ACLs.

## Validation

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --workspace --locked
python3 scripts/smoke_tui.py
```

Application/adapter MSRV is Rust 1.96; validate the workspace on `+1.96.1`. The independent `demi-core` MSRV remains 1.89: test it with `cargo +1.89.0 test -p demi-core --locked`. The retained `spikes/wasmtime/` workspace uses `+1.96.1` and its own lockfile. Default CLI/demo still remain scripted until the redesign lands; never run live provider tests or inspect real credentials without explicit authorization. The old DMI-015 missing-key manual smoke is held, not the next task. Completed DMI-001–014 live in `docs/tickets/done/`; active work is indexed in `docs/tickets/README.md`. PTY smoke is Unix-only. Add deterministic tests for durable transitions, race/restart failure points, capability denials, and frontend fallback behavior. Tests must not require credentials/network or touch the user's actual workspace/database. Commit `Cargo.lock`; never commit databases, credentials, or `target/`.

## Delegation

Honor the owner's preference to keep working through the entire backlog and delegate almost all implementation work: use available **Luna max** agents for well-defined bounded tasks and **Sol xhigh** for ambiguous/high-risk work or review. Resolve available model identities rather than inventing names. Give each agent explicit file ownership and a shared contract; require evidence, consume all results, review integration. Do not let subagents mutate shared jj history concurrently.
