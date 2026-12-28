# Working on Demi

## Pick up a session

1. Start from the active owner request or handoff. Read the relevant parts of [Design](docs/architecture.md) and check [upstream assumptions](docs/architecture.md#upstream-integrations) when changing an integration.
2. Use **jj**, not git. Inspect `jj diff -r @` first. Continue a revision only for the same task; otherwise create and describe a new one. For Demi workers, choose shared or independent workspace placement at dispatch; do not create a fallback checkout if provisioning fails.
3. Do a bounded piece of work and test it. Report evidence and limits in the handoff. Update the design rationale or operator instructions when their boundaries change; don't turn repository docs into a work log.

## Design constraints

- **Demi is a dispatcher, not a harness.** Never add an agent loop, provider client, tool implementation, prompt/context management or compaction. Those belong in Pi, Claude Code or a harness extension.
- Linux and macOS are equally first-class; no Windows. You develop on Linux; the release workflow runs the full test suite on Linux x64 and builds and smoke-tests archives on the three native runners. The owner's real-Mac check is still required for interactive macOS validation. Write no hand-written OS-specific code paths (`cfg(target_os)`): use cross-Unix crates (`nix` POSIX APIs, tokio). Clipboard and desktop alerts use terminal protocols, not host-local services. Explicit text copies on a direct route may use unconfirmed OSC 52 only when OSC 5522 support isn't advertised, never to retry a write. Use XDG paths on both OSes. If an OS-specific branch seems unavoidable, stop and raise it with the owner.
- Respect the [architecture boundary](docs/architecture.md#architecture-boundary). Only `demi-adapters` knows harness wire formats, and rendering sees only `demi-protocol` types. The Pi bridge stays thin and uses types generated from the Rust schema.
- Harness session files are the truth. One writer per session (the attach lease). Never replay or auto-resume work. Persist intent before external work, and reconcile on start.
- Only the admission snapshot for an eligible, verified Demi-owned workspace enables `snapshot.auto-update-stale`; all other Demi jj commands disable it. Never delete a directory Demi didn't create.
- Make no sandbox or security claims: agents run with the owner's authority. Distinguish source checks and offline tests from live evidence. Ask before expanding the owner-defined product boundaries.

## Validation

For implementation changes:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
node bridge/node_modules/typescript/bin/tsc -p bridge  # provision first (bridge/README.md)
```

`cargo test` also runs the schema/TypeScript staleness checks and the bridge's Node tests. Run strict TypeScript separately with the provisioned declarations.

Use the toolchain pinned in `rust-toolchain.toml`; set `RUSTUP_TOOLCHAIN` to that pin if the shell exports a different version. Keep the pin and `Cargo.lock` checked in. Never share a Cargo target between jj working copies: Cargo can then run another checkout's test binaries. Keep disposable output outside the working copy; use the launch's [cache directory](docs/guide.md#build-output-and-cache) when available.

Check codecs against fixtures, the daemon and writer lifecycle against the fake harness, workspace behavior in disposable jj repos, and the TUI in a PTY. Tests must not need credentials or the network, or touch the owner's real repos, harness sessions or Demi state. Use temporary HOME/XDG state. Live harness calls and fixture recording need explicit owner authorization. Never commit databases, credentials, process logs or build output. Report hosted macOS build and smoke-test evidence separately from the owner's interactive macOS runtime check.

For docs-only changes, validate links and claims against the source; do not build or launch live agents just to substantiate existing behavior.

## User-facing changes

- Read [UX guidance](docs/UX.md) before changing an owner workflow. Use [experience-demi](.pi/skills/experience-demi/SKILL.md) to exercise it, then [evaluate-demi](.pi/skills/evaluate-demi/SKILL.md) to judge the evidence. Fix in-scope problems and repeat the affected steps on the final revision. Include a review artifact or report the specific gap and available evidence. This supplies the journey review below.
- When owner feedback establishes a reusable preference, update [UX guidance](docs/UX.md) in the same change and mention it in the handoff. Preserve the reason and scope, revise superseded advice, and keep one-off requests local to the task.

## Reviews

- Every ticket gets an independent adversarial review **and** a user-journey review. For implementation changes, walk the affected [owner workflow](README.md#a-typical-session) end to end against the built CLI/TUI with the fake harness. Report what the owner would encounter, not only individual test results.
- Don't add machinery for niche, unconfirmed failure cases (crash windows, races) without an observed failure or a reproduced one that matters to the owner. Prefer documenting the limit.

## Delegation

The owner prefers to delegate most implementation:
- **Luna max** for well-defined, bounded tasks;
- **Sol xhigh** for ambiguous or high-risk work, and for independent review.

Resolve the available model identities rather than inventing names. Give each agent explicit file ownership and a shared contract on the lead's pull-only board, and require evidence. Consume every result and review the integration yourself. Don't let subagents mutate shared jj history concurrently. The original lead folds independent work into one linear candidate lineage, removes its disposable descendants and their workspaces, and reports the exact base and tip with evidence and limits. These are workflow defaults: the owner's clear direct instruction or standing delegation can authorize a director or lead to act within scope, including landing or publishing code. Stage privately and finish investigation, internal review, checks and edits before publishing one finished owner-facing artifact per review round, without waiting for approval. Revise at the same key only in response to a delivered browser **Request revision** for that edition; never republish to add progress. Verify the target and material preconditions; do not infer additional authority from review, boards, or worker results. Actual tool and platform limits still apply.
