# DMI-015 — Usable MVP coding workflow gate

- **Phase / priority:** 1 MVP exit gate / P0
- **Status:** Planned
- **Depends on:** [DMI-006](DMI-006-verified-streaming-provider.md), [DMI-007](DMI-007-effect-ledger-crash-matrix.md), [DMI-008](DMI-008-safe-read-tools.md), [DMI-009](DMI-009-workspace-path-confinement.md), [DMI-010](DMI-010-approved-write-and-process-tools.md), [DMI-011](DMI-011-bounded-scheduler-mail-acl.md), [DMI-012](DMI-012-context-search-compaction.md), [DMI-013](DMI-013-on-demand-skills.md), [DMI-014](DMI-014-client-command-event-api.md)
- **Design:** [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

One documented, reproducible vertical workflow: ask the real provider to inspect a repository, delegate a bounded subtask before local implementation, await and receive the child result, propose a bounded edit, request user approval, apply it, run an approved test, and report the result. The model must also be able to message an authorized child and request user input. A child can be spawned and controlled without freezing the root UI. User-requested sibling fan-out is bounded; no unconstrained recursive delegation. This is an MVP gate, not a security certification.

## Acceptance

- Works on a disposable fixture workspace and one configured provider without API keys in test artifacts.
- Read/edit/process tools all use common ACL, path, approval and effect ledger; no approval bypass through nested tool/provider output.
- Steer/cancel and child navigation work during a delayed stream/tool; late results are fenced. `await_agent` parks the parent; awaited child completion durably delivers the result and wakes the parent exactly once. Duplicate notifications do not create duplicate turns or echo loops.
- Crash matrix leaves ambiguous effects visible as `needs_attention`; restart recovers transcripts, mail, search and pending operator actions.
- User can inspect exact proposed mutation/process command before approving and can decline without effect. A deterministic model fixture verifies delegation-first root behavior, `spawn_agent`/`await_agent`/`message_agent`/`request_input`, and explicit user fan-out at and above configured bounds.

## How to test

Automated end-to-end test uses mock provider/tool/process/approval with scripted failpoints and delayed children; cover parent wakeup/restart, request-input/resume, quota rejection, and no notification echo. Manual smoke with a real opt-in provider and disposable repo documents setup and sanitized outcomes. Do not record benchmarks or mark MVP done without observed test results.

## Bounded isolated contribution: explicit owner resource consumer

A separate offline CLI consumer now exposes `resources list --sources ABSOLUTE_JSON` and
`resources apply COMMAND_ID AGENT_ID --sources ABSOLUTE_JSON (--skill NAME | --prompt NAME --variables ABSOLUTE_JSON) --confirm`.
It reuses `demi-resources` discovery/selection and the DMI-014 local-owner Client;
there is no ambient root scan, provider-context role/version change, automatic
selection, tool grant, approval, dispatch, or provider startup. Selected content
and complete provenance are compact JSON in one ordinary User message, remain
marked untrusted, and fail as a whole above the 12 KiB message limit. See the
[consumer contract and isolated evidence](../research/resource-consumer.md).

Isolated tests cover metadata-only listing, strict bounded source/variable
JSON, path/diagnostic privacy, disabled and untrusted source policy, selected-only
provenance, literal-once template interpolation, exact/over 12 KiB behavior,
Client idempotency/conflict across CLI reopen, snapshot/FTS and actual
`provider::project` User-untrusted projection, unchanged grants/no invocation,
and post-commit output failure. Linux success cases are gated to Linux; portable
parser/config/database errors remain covered, and a macOS-conditional apply test
expects the fixed fail-closed error with the transcript unchanged. Serde-built
source-boundary fixtures first assert valid JSON, then prove 32 distinct disabled
sources succeed without roots, 33 unique IDs fail the count limit, and exactly
two matching IDs fail duplicate validation. On Linux, **12 focused tests passed**,
then passed **20 default-parallel repetitions (240 checks)**. Rust 1.96.1 fmt,
strict workspace Clippy, the locked workspace suite (**437 tests**), locked
workspace build and Unix PTY smoke passed; the full suite used two build jobs
with dev/test debug info and incremental compilation disabled to limit disk
pressure. These settings affect debug symbols/build artifacts, not runtime
behavior. The macOS conditional fixture was not executed (Linux host; only the
Linux Rust target installed), and no target installation or network was used.
Parent also passed **189 Rust 1.89.0 `demi-core` tests**. No live provider,
credentials, external network, actual user resource roots, or user database
were used. The projection fixture proves the actual existing context function,
not a live provider call.

Fresh independent Sol review of the complete source and documentation returned
exact **CLEAN in round 2**, after one test-only fix round. The fix corrected the
source-boundary fixtures to use valid JSON and distinguish the 32-source
success case, 33-unique-ID count failure, and exactly-two-matching-ID duplicate
failure; Linux-only success coverage stays cfg-gated and the macOS fail-closed
fixture remains conditional. No production-code review fixes were needed.

This increment is accepted within its bounded Linux/offline owner-input scope,
but DMI-015 remains Planned. It does not supply the complete
read/delegate/edit/process workflow or manual owner-authorized provider smoke,
and it does not integrate with the Process/P0 product workflow or establish MVP
acceptance.

## Current combined-parent baseline

The resource consumer now shares an automatically merged root revision with the
independently accepted Process library implementation. Parent validation of that
combined tree passed Rust 1.96.1 fmt, strict workspace Clippy, **491 workspace
tests / 10 ignored**, build and Unix PTY smoke, plus **228 Rust 1.89.0 core
tests**. The merge had no conflicts or hand-written integration changes; there
is no new review verdict for the merged tree. The separate parent review rounds
and validation scopes are recorded in the [integration handoff](../research/resource-consumer.md#combined-parent-integration-baseline).

This is one bounded DMI-015 contribution only. The native resource API still has
no automatic provider consumer; the CLI is an explicit owner-input action whose
stored, searchable content may reach a provider on a separate later start. The
remaining automated vertical workflow and owner-authorized manual MVP gate stay
pending.
