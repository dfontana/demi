# Demi — project ledger

## Pickup in one minute

**Durable multi-agent foundation + opt-in OpenAI adapter. Not yet a coding agent.**

Done: **DMI-001–007, DMI-009 and DMI-011** (DMI-004/005 are isolated experiments; DMI-009 remains an unexposed library). Active: **[DMI-008 audited read-only coding tools](docs/tickets/DMI-008-safe-read-tools.md)**. Confined read/list/search policy primitives now exist in `demi-workspace::readonly`, but **they are not exposed to models**. Next implement explicit per-agent workspace grants and durable native-tool dispatch/results; see [detailed remaining steps](docs/research/read-tools.md). Its safety dependencies now pass. Follow the [30-ticket roadmap](docs/ROADMAP.md); do not bypass authorization, path, or approval gates.

Application/adapter require **Rust 1.96**, tested on **1.96.1**. `demi-core` still supports **1.89** independently. Wasmtime stays outside the workspace; Rig's low-level API is now used only in `demi-provider`, never in the kernel or as an agent runner.

## Delivered

- SQLite WAL/FULL durability, schema-v4 migrations, root-scoped FTS5 literal search, deduplicated commands, transcripts/mailboxes/audit events.
- Bounded in-process provider tasks, one turn per agent, reserved root slot, per-Store supervisor ownership, cancellation and stale-result fencing.
- Child completion notifications, human input waits, boundary steering, subtree cancellation, conservative interruption/explicit retry.
- Ratatui navigation/input/transcript scrolling, terminal restoration, CLI inspection and operator effect recovery.
- Durable intent → single-winner dispatch → fenced outcome ledger, atomic result/transcript/mail/FTS commits, intermediate effect completion, explicit ambiguity and operator reconciliation.
- Opt-in OpenAI Chat Completions adapter using Rig 0.44.0, bounded raw HTTP/SSE, stable tool-call identity, structured results/errors/usage, credential-safe fields and routable transient progress. The host executes only four authorized agent-control operations; no filesystem/shell tools yet.
- Architecture/security docs, four ADRs, Pi extension requirements, 30 tickets, CI lanes and reproducible local tests.

## How to run

Default remains local/scripted: `cargo run --locked -- tui` or `demo`.

For explicitly authorized network access, set `OPENAI_API_KEY` through your environment/secret manager, then:

```sh
cargo run --locked -- --db .demi/openai.sqlite tui --provider openai --model MODEL
```

Use a separate DB to avoid sending existing scripted conversations. Ready agents in the chosen store schedule at startup. Model and key are required; the only production endpoint is official HTTPS OpenAI. No live calls or real credentials were used in development. `effects --agent ID` shows provider/model/result/error/usage after restart. Close TUI first: Store ownership is exclusive.

## Observed validation — 2026-10-12, Linux x86_64

| Check | Result |
|---|---|
| `cargo +1.96.1 fmt --all -- --check` | Pass |
| `cargo +1.96.1 clippy --workspace --all-targets --locked -- -D warnings` | Pass |
| `cargo +1.96.1 test --workspace --locked` | **103 tests pass**, including two subprocess helper entry points |
| `cargo +1.89.0 test -p demi-core --locked` | **58 tests pass**, independent kernel MSRV verified |
| `cargo +1.96.1 build --workspace --locked` | Pass |
| `python3 scripts/smoke_tui.py` | Pass on real Unix PTY |
| Wasmtime standalone spike, Rust 1.96.1 | fmt/Clippy/build and **9 tests pass** |
| Rig standalone spike, Rust 1.96.1 | **7 tests pass**; fmt/Clippy/build also passed on 1.99 |

CI is defined, not remotely observed. All provider tests use loopback HTTP/SSE, no credentials or external calls. The PTY test exercises navigation, user waits, steering/cancellation, independent root input, **SIGKILL during a persisted running turn**, restart into `needs_attention`, explicit retry, and restoration on `/quit` and SIGTERM.

## Gate decisions and review fixes

- **Wasmtime 49.0.2:** typed versioned WIT, fixture-only grant, no WASI; ABI/import/malformed bytes, memory/table limits, fuel, noncooperative deadlines/cancellation and async host-wait tests. GO for API feasibility, **not** production host/unsafe tools. [Evidence](docs/research/wasmtime-spike.md).
- **Rig 0.44.0:** low-level streaming passed; reuse rather than duplicate the wire parser. Review fixed a false-positive disconnect assertion. Higher adapter/application MSRV was adopted explicitly, without raising the kernel's. [Spike](docs/research/rig-spike.md), [integration](docs/research/provider-adapter.md).
- **Ledger:** v1→v2→v3 retains transcripts/FTS; migration errors roll back. Review fixed untracked claims after dispatch-prepare failure, late-result/reconciliation conflicts, unsafe recipient-key reuse and intermediate completion. Recipient keys bind trusted-host operation fingerprints; no exactly-once claim. [Crash matrix](docs/research/effect-ledger.md).
- **Provider:** review added pre-decoder raw-body limits, immediate numeric-only HTTP errors without body reads, original tool-ID verification (Rig may synthesize IDs), strict argument validation, truncated-finish rejection, routable progress and per-agent isolation for malformed typed results. Tests include no-delimiter SSE and hanging/large HTTP error bodies.
- **Workspace confinement:** `demi-workspace` pins a root directory, resolves relative names with Linux `openat2` beneath/no-symlinks/no-mount-crossing, checks an `O_PATH` inode before opening it for read, and bounds reads. Review eliminated the special-device open-time side-effect gap and added deterministic post-pin replacement and concurrent-growth regressions. Ten tests pass. Linux requires `openat2` and verified procfs; other platforms fail closed. No writes or model-facing tools. [Evidence](docs/research/workspace-confinement.md).
- **Read-tool primitives (partial DMI-008):** bounded directory enumeration and read/list/literal-search, protected/explicitly ignored paths, exact-token/sensitive-line redaction, cooperative cancellation and typed untrusted output. Five new tests pass. `.gitignore` parsing, agent workspace grants, runtime dispatch and end-to-end audit tests are still absent. Do not advertise model-facing filesystem tools. [Remaining work](docs/research/read-tools.md).
- **Delegation:** opaque host run authority (never passed to the model), finite atomic grants/quotas, four control operations, paired provider call/result history, parked waits and typed `/code`/`/fanout` policy. Review fixed savepoint rollback, duplicate delivery, mail echo loops, quota leaks and split tool context. Integration then added immutable per-task/attempt outcomes, exact delayed awaits, retry attempt identity without budget reset, causal ordering of queued input, and round limits that count repeated receipts. Six added task-identity tests cover restart and genuine schema-3 upgrade. The final integration patch was directly reviewed/tested; delegated follow-up hit its usage limit. [Evidence](docs/research/authorized-delegation.md).
- **Foundation:** review fixed supervisor scope, lock lifetime across abandoned queued DB writes, FTS interpretation, TUI viewport/error behavior and first-frame signal-handler race. Historical foundation validation was 26 tests; ledger checkpoint was 42; current totals above supersede them.

## Known limits / do not build assumptions on these

- **No filesystem/coding tools yet.** Authorized model controls exist. `/code` explicitly chooses delegation-first behavior; ordinary text remains a general task, with no keyword heuristic. `/fanout N` is user-authorized and bounded. Children cannot recursively spawn or message arbitrary siblings unless the owner grants it.
- Native Store lifecycle/ledger/reconciliation APIs are trusted. Caller-supplied IDs, effect classes, operation fingerprints and evidence are not authenticated authority. Manual `recover` against a live shared Store remains misuse; never expose raw Store methods to guests/RPC.
- Single recognized control calls execute transactionally and produce exact typed results. Unknown/multiple proposals still park with no approval/resolve workflow. A model cannot self-grant filesystem/process access. Native owner APIs must never be exposed unchecked through RPC/plugins.
- Provider context currently takes only the newest 16 entries / 12 KiB; no complete instruction/provenance management or compaction. Snapshots load full transcripts/mail; polling and scheduler scans remain unpaginated. DMI-012/014 address these.
- Exact-token output redaction is not general secret detection. Encoded/transformed/unrelated secrets and workspace content can remain sensitive. Raw error bodies/headers are not persisted. Header memory, individual transport chunk allocations, dependency tracing and full transitive security/license audit remain limits. No live-provider compatibility or cross-platform test yet.
- File locks protect cooperating canonical-path openers, not hard-link aliases, hostile replacement, or unrelated SQLite clients. Drop may retain the lock briefly until queued work drains. Use trusted local paths; close TUI before inspection.
- No automatic replay. Explicit provider retry may duplicate billing. Cancellation fences DB commits, not external effects. Native blocking code cannot be forcibly stopped by dropping a future; Wasmtime proof is isolated, not the runtime host.
- Root slot prevents child saturation, not a stalled root request or shared-store blockage. One root turn runs at a time. UI input is append/backspace, not Helix/full grapheme editing; only the active root tree is shown.
- Backup/restore, schema upgrades beyond v4, secure file permissions, package trust, release packaging, numeric performance baselines and license selection remain outstanding. SIGKILL cannot restore real-terminal modes; `reset` may be necessary.

## Working agreements

Read `AGENTS.md`. Use jj, separate unrelated revisions, disjoint files/workspaces for parallel agents, and update this ledger/tickets only after observed validation. Preserve the small kernel boundary. Prefer reused infrastructure crates; spend design effort on durability, authorization, control and extension contracts. No live provider tests without explicit authorization.
