# Working on Demi

## Pick up a session

1. Read `STATUS.md`, `docs/ROADMAP.md` (milestones, backlog, open gaps, risks), `docs/SCOPE.md` (what Demi won't do), `docs/OPEN-QUESTIONS.md` (questions waiting on the owner), and the parts of `docs/DESIGN.md` you'll touch. Check external facts in `docs/REFERENCE.md`, not from memory.
2. Use **jj**, not git. Inspect `jj diff -r @` first. Continue a revision only for the same task; otherwise create and describe a new one. For Demi workers, choose shared or independent workspace placement at dispatch; do not create a fallback checkout if provisioning fails.
3. Do a bounded piece of work and test it. Keep `STATUS.md` short and current: replace stale entries rather than appending history (jj keeps it), record evidence and limits briefly, and leave an explicit next action. Update DESIGN.md whenever behaviour or a boundary changes. When the owner answers a question, take it out of `docs/OPEN-QUESTIONS.md` and record the answer where it applies: DESIGN, SCOPE or ROADMAP.

## Design constraints

- **Demi is a dispatcher, not a harness.** Never add an agent loop, provider client, tool implementation, prompt/context management or compaction. Those belong in Pi, Claude Code or a harness extension.
- Linux and macOS are equally first-class; no Windows. You develop on Linux; macOS is verified by the owner's real-Mac check (there is no CI, by the owner's choice). Write no hand-written OS-specific code paths (`cfg(target_os)`): use cross-Unix crates (`nix` POSIX APIs, `notify-rust`, `arboard`, tokio). Use XDG paths on both OSes. If an OS-specific branch seems unavoidable, stop and raise it with the owner.
- Keep to the crate boundaries and dependency rules in DESIGN §3. Only `demi-adapters` knows harness wire formats, and rendering sees only `demi-protocol` types. The Pi bridge (`bridge/`, TypeScript) stays thin, and its types are generated from the Rust schema.
- Harness session files are the truth. One writer per session (the attach lease). Never replay or auto-resume work. Persist intent before external work, and reconcile on start.
- Every jj command Demi runs sets `snapshot.auto-update-stale=false`. Never delete a directory Demi didn't create.
- Make no sandbox or security claims: agents run with the owner's authority. Never describe planned or unverified behaviour as implemented, and keep REFERENCE.md's evidence markers honest.

## Validation

From M1 on:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
node bridge/node_modules/typescript/bin/tsc -p bridge  # provision first (bridge/README.md)
```

`cargo test` also runs the schema/TypeScript staleness checks and the bridge's Node tests. Run strict TypeScript separately with the provisioned declarations.

Never share a `CARGO_TARGET_DIR` between jj workspaces: Cargo can then run another checkout's test binaries without rebuilding (STATUS › Validation). Run them with `RUSTUP_TOOLCHAIN=1.96.1` (the owner's shell exports a newer `RUSTUP_TOOLCHAIN`, which overrides `rust-toolchain.toml`). Pin the toolchain in `rust-toolchain.toml` when the workspace is created, and commit `Cargo.lock`.

Coverage expectations:
- codecs against `fixtures/`;
- shim and daemon against the fake harness (the shim tests are S2b's checks ported to Rust);
- workspaces against disposable jj repos;
- a PTY smoke test of the TUI.

Tests must not need credentials or the network, and must not touch the owner's real repos, Pi/Claude sessions or Demi state (use a temporary HOME). Live harness calls (S3, S4, fixture recording) need the owner's explicit authorization. Never commit databases, credentials, shim logs or `target/`.

## Reviews

- Every ticket gets an independent adversarial review, **and** a user-journey review: walk the owner's actual workflow (docs/DOGFOOD.md and DESIGN §2) end to end against the built CLI/TUI with the fake harness, as the owner would, and report what they'd hit.
- Don't add machinery for niche, unconfirmed failure cases (crash windows, races) without an observed failure or a reproduced one that matters to the owner. Prefer documenting the limit.

## Delegation

The owner prefers to keep working through the whole backlog and to delegate almost all implementation:
- **Luna max** for well-defined, bounded tasks;
- **Sol xhigh** for ambiguous or high-risk work, and for independent review.

Resolve the available model identities rather than inventing names. Give each agent explicit file ownership and a shared contract on the lead's pull-only board, and require evidence. Consume every result and review the integration yourself. Don't let subagents mutate shared jj history concurrently. The original lead folds independent work into one linear candidate lineage, removes its disposable descendants and their workspaces, and publishes the pinned review. It does not land or push.
