# Demi — project ledger

## Pickup in one minute

**Durable multi-agent foundation + opt-in OpenAI adapter. Not yet a coding agent.**

Done: **DMI-001–007, DMI-009 and DMI-011** (DMI-004/005 are isolated experiments; DMI-009 remains a host library). Active: **[DMI-008 audited read-only coding tools](docs/tickets/DMI-008-safe-read-tools.md)**. Its bounded read/list/literal-search path now has an opt-in library integration through `Runtime::start_with_tools`, schema-5 per-agent workspace grants and durable native dispatch/results. This is not a CLI/TUI feature: `Runtime::start`, the default CLI and TUI still expose no filesystem access. Explicit owner closure now safely pairs interrupted native proposals without replay or clearing effect ambiguity (Store API plus confirmed `close-native-call` CLI). Schema-7 immutable workspace registration and confirmed standalone grant/revoke configuration are now available, with fail-closed pinned Linux identity checks. Versioned `.gitignore` filtering is now implemented for new registrations, without silently upgrading old scopes. Useful result sizing and CLI/TUI runtime enablement remain open; see [current evidence and next actions](docs/research/read-tools.md). Follow the [30-ticket roadmap](docs/ROADMAP.md); do not bypass authorization, path, or approval gates.

**Host scope: Linux and macOS only. Windows is explicitly out of scope** for implementations, testing and releases. Shared Unix APIs replace compatibility branches; the workspace rejects other host targets at compile time. macOS confined filesystem and persisted workspace identity remain unimplemented and fail closed; Linux validation is not a macOS parity claim.

Application/adapter require **Rust 1.96**, tested on **1.96.1**. `demi-core` still supports **1.89** independently. Wasmtime stays outside the workspace; Rig's low-level API is now used only in `demi-provider`, never in the kernel or as an agent runner.

## Delivered

- SQLite WAL/FULL durability, schema-v7 migrations, root-scoped FTS5 literal search, deduplicated commands, transcripts/mailboxes/audit events.
- Bounded in-process provider tasks, one turn per agent, reserved root slot, per-Store supervisor ownership, cancellation and stale-result fencing.
- Child completion notifications, human input waits, boundary steering, subtree cancellation, conservative interruption/explicit retry.
- Ratatui navigation/input/transcript scrolling, terminal restoration, CLI inspection and operator effect recovery.
- Durable intent → single-winner dispatch → fenced outcome ledger, atomic result/transcript/mail/FTS commits, intermediate effect completion, explicit ambiguity and operator reconciliation.
- Opt-in OpenAI Chat Completions adapter using Rig 0.44.0, bounded raw HTTP/SSE, stable tool-call identity, structured results/errors/usage, credential-safe fields and routable transient progress. The host supports four authorized agent-control operations and, only through a separately opted-in native library host plus per-agent grants, three read-only workspace operations. The CLI/TUI does not configure this host; there are no write, shell or network tools.
- Architecture/security docs, four ADRs, Pi extension requirements, 30 tickets, CI lanes and reproducible local tests.

## How to run

Default remains local/scripted: `cargo run --locked -- tui` or `demo`.

For explicitly authorized network access, set `OPENAI_API_KEY` through your environment/secret manager, then:

```sh
cargo run --locked -- --db .demi/openai.sqlite tui --provider openai --model MODEL
```

Use a separate DB to avoid sending existing scripted conversations. Ready agents in the chosen store schedule at startup. Model and key are required; the only production endpoint is official HTTPS OpenAI. No live calls or real credentials were used in development. `effects --agent ID` shows provider/model/result/error/usage after restart. Close TUI first: Store ownership is exclusive.

## Observed validation — 2026-10-14, Linux x86_64

| Check | Result |
|---|---|
| `cargo +1.96.1 fmt --all -- --check` | Pass |
| `cargo +1.96.1 clippy --workspace --all-targets --locked -- -D warnings` | Pass |
| `cargo +1.96.1 test --workspace --locked` | **149 tests pass**, including two subprocess helper entry points |
| `cargo +1.89.0 test -p demi-core --locked` | **82 tests pass**, independent kernel MSRV verified |
| `cargo +1.96.1 build --workspace --locked` | Pass |
| `python3 scripts/smoke_tui.py` | Pass on real Unix PTY |
| Wasmtime standalone spike, Rust 1.96.1 | Historical evidence: fmt/Clippy/build and **9 tests pass**; not rerun for this increment |
| Rig standalone spike, Rust 1.96.1 | Historical evidence: **7 tests pass**; fmt/Clippy/build also passed on 1.99; not rerun for this increment |

One 2026-10-14 full-suite run had four intermittent failures in unchanged provider loopback tests (request-count and transport classification assertions); the focused 15-test provider rerun and subsequent full 140-test workspace run passed. Cause remains undiagnosed; do not treat rerun success as a stability fix. [Failure evidence](docs/research/read-tools.md#validation-evidence). macOS execution was not observed; Windows is out of scope.

CI is defined, not remotely observed. All provider tests use loopback HTTP/SSE, no credentials or external calls. The PTY test exercises navigation, user waits, steering/cancellation, independent root input, **SIGKILL during a persisted running turn**, restart into `needs_attention`, explicit retry, and restoration on `/quit` and SIGTERM.

## Platform-scope cleanup — 2026-10-14

Removed the CLI non-Unix signal fallback and unnecessary Unix-only symlink-test guard; added a Linux/macOS compile-time allowlist in `demi-core` (shared by all workspace crates). Workspace fail-closed branches now explicitly target macOS. Kept strict path-grammar rejection tests and upstream target-specific Cargo lockfile entries: neither implements Windows support. Architecture, contributor instructions, roadmap and relevant tickets now explicitly exclude Windows and track the outstanding macOS filesystem backend.

Parent validation on Linux: Rust 1.96.1 fmt, strict workspace Clippy, all **140 workspace tests**, build and PTY smoke passed; Rust 1.89.0 **82 core tests** passed. No live provider/credential access. macOS and rejected-target compilation were not executed (only the Linux target is installed); isolated spikes were unchanged and not rerun. Historical provider-test intermittency above remains unresolved.

## Ignore-policy increment — 2026-10-14

DMI-008 now has policy v2: confined, bounded root/nested `.gitignore` matching with negation and excluded-parent pruning, including direct deep reads. Built-in protection and explicit owner prefixes always win. New registrations use v2; old v1 scopes and `ReadOnly::new` retain explicit-only behavior. Upgrade by fresh registration and deliberate regrant. Per-operation policy caching observes later repository edits without rebinding scopes; it is not an atomic filesystem snapshot. Malformed/unreadable/unsafe/over-budget policy fails the whole operation, not a partial search. Matcher dialect, bounds, dependencies and remaining limits are recorded in the [handoff](docs/research/read-tools.md#versioned-gitignore-policy).

Parent baseline: **140** workspace tests passed. Current parent checks: Rust 1.96.1 fmt, strict Clippy, **149** workspace tests, build and Unix PTY smoke passed; independent Rust 1.89.0 **82** core tests passed. Independent `openai-codex/gpt-6.1-sol` xhigh review of this increment against base `6df2cf24` returned **CLEAN** in one round, with no fix rounds. No live provider/credential access; no macOS run or unchanged spike reruns. Prior provider-test intermittency was not observed, but remains undiagnosed. The existing platform-scope revision is preserved separately. CLI/TUI/default runtime still expose no filesystem tools.

## Gate decisions and review fixes

- **Wasmtime 49.0.2:** typed versioned WIT, fixture-only grant, no WASI; ABI/import/malformed bytes, memory/table limits, fuel, noncooperative deadlines/cancellation and async host-wait tests. GO for API feasibility, **not** production host/unsafe tools. [Evidence](docs/research/wasmtime-spike.md).
- **Rig 0.44.0:** low-level streaming passed; reuse rather than duplicate the wire parser. Review fixed a false-positive disconnect assertion. Higher adapter/application MSRV was adopted explicitly, without raising the kernel's. [Spike](docs/research/rig-spike.md), [integration](docs/research/provider-adapter.md).
- **Ledger:** v1→v2→v3 retains transcripts/FTS; migration errors roll back. Review fixed untracked claims after dispatch-prepare failure, late-result/reconciliation conflicts, unsafe recipient-key reuse and intermediate completion. Recipient keys bind trusted-host operation fingerprints; no exactly-once claim. [Crash matrix](docs/research/effect-ledger.md).
- **Provider:** review added pre-decoder raw-body limits, immediate numeric-only HTTP errors without body reads, original tool-ID verification (Rig may synthesize IDs), strict argument validation, truncated-finish rejection, routable progress and per-agent isolation for malformed typed results. Tests include no-delimiter SSE and hanging/large HTTP error bodies.
- **Workspace confinement:** `demi-workspace` pins a root directory, resolves relative names with Linux `openat2` beneath/no-symlinks/no-mount-crossing, checks an `O_PATH` inode before opening it for read, and bounds reads. Review eliminated the special-device open-time side-effect gap and added deterministic post-pin replacement and concurrent-growth regressions. Linux requires `openat2` and verified procfs; macOS fails closed pending its backend, while Windows/other host OSes are out of scope. DMI-008 now consumes this through an opt-in native read host; there are still no writes. [Evidence](docs/research/workspace-confinement.md).
- **Read tools (partial DMI-008):** schema 5 adds durable per-agent opaque workspace grants/epochs and native call records. `NativeReadHost` exposes bounded `read_file`, `list_files` and literal `search`; `Runtime::start_with_tools` persists proposals/results, checks grants at actual bounded-worker dispatch and fences output by run and grant epoch. Children do not inherit grants. Tests exercise end-to-end pairing, denials, revocation/capacity races, restart persistence, schema-migration rollback, host-failure isolation, identity separation and notification ordering. This is a library-only opt-in: CLI/TUI/default `Runtime::start` remain unchanged. Schema 6 now supports explicit interrupted-proposal closure with separate owner evidence, exact paired `interrupted` errors, durable fence checks and no automatic scheduling/replay. Store and confirmed CLI tests cover intent/start interruption, cancellation, reconciliation, reopen, idempotency/conflicts, late output, queued-input/notice order, and migration rollback. Parent CLI integration caught and fixed an unnecessary dependency on runtime provider-ID naming. An independent Sol xhigh recovery/API/migration/CLI review returned CLEAN (one round). Schema 7 now adds immutable owner workspace registration descriptors, pinned-identity reconstruction, and confirmed standalone register/list/grant/revoke commands without enabling runtime tools. Tests cover registered-runtime pairing, no inheritance, saved ignores, identity/policy denials, reopen, migration rollback and CLI confirmation. Parent integration shared the epoch mutation path with legacy grants and strengthened public-API/malformed-descriptor coverage. Configuration review round 1 found and prompted fixes for trailing slash/dot symlink-root bypasses and a missing non-Linux test guard; round 2 caught Windows-incompatible absolute-path test fixtures, now replaced with temporary-directory paths. Final independent Sol xhigh review returned CLEAN (three completed rounds, two fix rounds; one intermediate quota-blocked attempt resumed later). Validation evidence and the intermittent provider-suite failure are recorded above. Policy-v2 `.gitignore` filtering is now implemented as described above. Outstanding: resolving the effective ~4 KiB serialized runtime-result cap against the 12 KiB provider context budget before CLI/TUI host enablement. See [current evidence and remaining work](docs/research/read-tools.md).
- **Delegation:** opaque host run authority (never passed to the model), finite atomic grants/quotas, four control operations, paired provider call/result history, parked waits and typed `/code`/`/fanout` policy. Review fixed savepoint rollback, duplicate delivery, mail echo loops, quota leaks and split tool context. Integration then added immutable per-task/attempt outcomes, exact delayed awaits, retry attempt identity without budget reset, causal ordering of queued input, and round limits that count repeated receipts. Six added task-identity tests cover restart and genuine schema-3 upgrade. The final integration patch was directly reviewed/tested; delegated follow-up hit its usage limit. [Evidence](docs/research/authorized-delegation.md).
- **Foundation:** review fixed supervisor scope, lock lifetime across abandoned queued DB writes, FTS interpretation, TUI viewport/error behavior and first-frame signal-handler race. Historical foundation validation was 26 tests; ledger checkpoint was 42; current totals above supersede them.

## Known limits / do not build assumptions on these

- **No complete coding workflow or CLI/TUI filesystem execution yet.** Standalone owner registration/grant/revoke configuration exists, but does not install a runtime host. Registered identity currently requires Linux birth-time/mount/boot data; reboot or identity/policy changes require fresh registration and deliberate regrant. The registry list is unpaginated, with no retirement UI. Opt-in library users can enable only the three bounded native reads with an explicit host and per-agent scope grant; default `Runtime::start` and CLI/TUI do not expose files. Authorized model controls exist. `/code` explicitly chooses delegation-first behavior; ordinary text remains a general task, with no keyword heuristic. `/fanout N` is user-authorized and bounded. Children cannot recursively spawn or message arbitrary siblings unless the owner grants it.
- Native Store lifecycle/ledger/reconciliation APIs are trusted. Caller-supplied IDs, effect classes, operation fingerprints and evidence are not authenticated authority. Manual `recover` against a live shared Store remains misuse; never expose raw Store methods to guests/RPC.
- Single recognized control calls execute transactionally and produce exact typed results. Unknown/multiple proposals still park with no approval/resolve workflow. A model cannot self-grant filesystem/process access. Native owner APIs must never be exposed unchecked through RPC/plugins.
- Provider context currently takes only the newest 16 entries / 12 KiB; no complete instruction/provenance management or compaction. Native read results have a tighter effective ~4 KiB serialized wrapper cap, despite the workspace primitive and adapter's 16 KiB ceilings; practical larger-result workflow/paging is unresolved. Snapshots load full transcripts/mail; polling and scheduler scans remain unpaginated. DMI-012/014 address these.
- Exact-token output redaction is not general secret detection. Encoded/transformed/unrelated secrets and workspace content can remain sensitive. Raw error bodies/headers are not persisted. Header memory, individual transport chunk allocations, dependency tracing and full transitive security/license audit remain limits. No live-provider compatibility or cross-platform test yet.
- File locks protect cooperating canonical-path openers, not hard-link aliases, hostile replacement, or unrelated SQLite clients. Drop may retain the lock briefly until queued work drains. Use trusted local paths; close TUI before inspection.
- No automatic replay. Explicit provider retry may duplicate billing. Interrupted native proposals without a paired result block Retry even after effect reconciliation; use explicit `close-native-call` after recovery to close the pair without changing its effect outcome. Closure does not retry or revive cancelled agents. Cancellation fences DB commits, not external effects. Native blocking code cannot be forcibly stopped by dropping a future; permits remain held across runtime restart and capacity is fixed for a live Store. Wasmtime proof is isolated, not the runtime host.
- Root slot prevents child saturation, not a stalled root request or shared-store blockage. One root turn runs at a time. UI input is append/backspace, not Helix/full grapheme editing; only the active root tree is shown.
- Backup/restore, schema upgrades beyond v7, secure file permissions, package trust, release packaging, numeric performance baselines and license selection remain outstanding. SIGKILL cannot restore real-terminal modes; `reset` may be necessary.

## Next bounded action

Continue DMI-008 with a practical bounded-result policy under the 12 KiB provider context budget; the current ~4 KiB serialized runtime envelope still replaces larger host results with `limit`. Consider explicit paging/ranged reads or a revised bounded allocation, and test public APIs plus provider context/pairing. Do not enable a CLI/TUI read host before this gate and final operational acceptance pass. Preserve v1 explicit-only semantics and v2 confined `.gitignore` behavior; policy-version/explicit-prefix changes require fresh registration/regrant, while v2 repository rules are deliberately reloaded each operation. Preserve schema-7 immutable opaque scope/root/policy registration, fail-closed pinned identity checks (including deliberate re-registration after reboot), no ambient CWD/child inheritance, and interrupted-call closure/explicit Retry guarantees. See [read-tool handoff](docs/research/read-tools.md).

## Working agreements

Read `AGENTS.md`. Use jj, separate unrelated revisions, disjoint files/workspaces for parallel agents, and update this ledger/tickets only after observed validation. Preserve the small kernel boundary. Prefer reused infrastructure crates; spend design effort on durability, authorization, control and extension contracts. No live provider tests without explicit authorization.
