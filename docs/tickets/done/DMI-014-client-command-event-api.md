**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence.

# DMI-014 — Frontend-neutral commands and replayable events

- **Phase / priority:** 1 MVP / P0
- **Status:** Done — accepted bounded host-derived in-process Client API; not authenticated RPC or full MVP completion
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-003](DMI-003-foundation-validation.md), [DMI-011](DMI-011-bounded-scheduler-mail-acl.md)
- **Design:** [ADR-0001](../../decisions/0001-kernel-boundary.md), [Architecture](../../ARCHITECTURE.md)

## Deliver

Stabilize a client API for command submission, agent list/snapshot/search and event replay/follow. Include the host-authorized caller context and the typed model-directed agent-control operations delivered by DMI-011 (`spawn_agent`, `await_agent`, `message_agent`, `request_input`). The same contract serves Ratatui and later frontend transports. Receipts mean durably accepted; final outcomes and best-effort stream progress are typed separately.

## Acceptance

- Commands include stable idempotency identity and a caller/principal context authenticated or derived by the host, not accepted as unchecked model-supplied identity; duplicate behavior is deterministic.
- Events have monotonic cursor, schema version, agent/run identity and origin; replay after cursor has no gaps/duplicates under concurrent writes and subscription start.
- Snapshot-plus-subscribe cannot miss the transition between fetching snapshot and following events.
- Slow/disconnected consumers are bounded and can resume from cursor; no UI or DB writer is blocked by a subscriber.
- API types contain no Ratatui, provider-SDK, rusqlite or Wasmtime runtime types.

## How to test

Contract test both scripted TUI adapter and in-process fake client; race event writes with replay/subscribe and reconnect after dropped updates. Assert a durable final message can always be recovered from snapshot/events after missed transient deltas. Test caller scope enforcement and typed model-agent operations, including an awaited child completion wake event without duplicate replay.

## Accepted implementation

See [the exact local client contract](../../research/client-api.md). This implementation is integrated with DMI-012 and DMI-013. Fresh independent Sol xhigh review of the merged integration (`uqtozrup`, against `ff0eefbe`) returned exact CLEAN in round 1 with zero integration fixes; parent-observed combined validation passes at 425 workspace / 189 core MSRV tests plus fmt, strict Clippy, build and Unix PTY. `Store::local_client`
provides trusted native bootstrap; `Client::for_root` attenuates to one root.
Typed commands cannot supply an actor, and command keys are stable per capability
scope. SQLite-worker authorization precedes duplicate lookup/application.
`ClientSnapshot` atomically captures authorized state/list and log cursor;
version-1 client envelopes wrap existing rows without a database migration. Origins
report only recorded command/run evidence, never invented authenticated principals.
Bounded replay returns explicit high-water cursor/has-more/zero retention floor;
pull-based follow has no subscriber producer queue or snapshot/start race. Separate
bounded, scoped, lossy progress cannot lose a durable final transcript/result.
`Client::search_page` uses the same capability scope in the SQLite worker and checks
root authorization even for empty queries. Context summary selection remains explicit
and is not inferred from search results.

The actual TUI uses typed root-scoped commands, atomic snapshots and durable
replay; CLI inspection/demo use Client as well. Typed `ModelControl` decoding is
used by the real dispatcher, but execution still requires the trusted runtime's
retained `RunAuthority`, active invocation and existing grants/routing/quotas.
Trusted Store/operator/effect APIs remain compatible and are not RPC endpoints.

### Observed validation (Linux, isolated fixtures, offline)

- Rust 1.96.1 fmt check, strict workspace/all-target Clippy, locked/offline workspace
  tests (**374 passed**) and workspace build: pass.
- Rust 1.89.0 locked/offline `demi-core` tests: **173 passed**.
- `python3 scripts/smoke_tui.py`: pass on real Unix PTY, including crash/retry and
  explicit default-off Read/Write startup/rejection.
- Core client suite: **10 tests**, **20 default-parallel suite repetitions** pass
  on the R1-fixed code; the real TUI-client adapter fixture and all existing
  delegation/RunAuthority/ACL suites pass in the full workspace run.
- A new private real-schema origin-correlation fixture also passes on both MSRVs.
- An initial focused run rejected an existing compatibility fixture's ignored
  `actor_id` extra field. The typed decoder was corrected to preserve that behavior:
  extra fields remain data, never identity/authority. All final checks above passed
  afterward. No provider-loopback intermittency was observed in the final run.

### Review R1 — historical origin collision (fix candidate)

Independently reproduced before the fix with
`cargo +1.96.1 test -p demi-core --test client coding_batch_event_cannot_acquire_a_later_unrelated_control_origin --locked --offline`:
**1 failed**, expected `Kernel`, observed `RecordedRun`. A completed coding batch's
`child_wait_delivered` at cursor **7** initially had `Kernel`/`None`; a genuine
later parent `request_input` reused the child ID as its call ID and changed that
same replayed envelope. No direct SQL, forged authority, credentials or provider
network was involved in this public-API reproduction.

`store::client::recorded_run` now checks the producer's actual identity family,
matching operation and durable event order rather than treating every `call_id`
as a control identity. Await deliveries require matching child/task epoch/attempt
and an earlier exact dispatch; a later same-task await receipt is not evidence
for the earlier batch delivery. The public fixture checks both collisions,
byte-identical original envelopes after later writes and reopen, and genuine
input/dispatched origins. Existing spawn/await tests now explicitly assert their
correct origins. The fallback audit also fences explicit run references by
actor/recorded claim, fences invocation lifecycle references by their actual
creation event, excludes unrelated/mixed-family fields, and tests a later await
in an already-claimed run plus wrong-agent references. Ambiguous batch events
remain `Kernel`/`None`; no current/latest-run or ID-prefix inference was added.

Final commands actually observed on Linux after the fix (all Cargo commands
locked/offline where applicable): Rust 1.96.1 fmt check, strict all-target workspace
Clippy, **374 workspace tests**, build, and the real Unix PTY smoke; Rust 1.89.0
**173 core tests**. The **10-test** default-parallel client suite passed **20/20**
repetitions. The only failure in this fix round was the intentional pre-fix
regression above; no provider-loopback intermittency was observed. The prior
candidate had 372 workspace / 171 core tests; this adds one public client test
(with two collision cases) and one private origin-resolution test. At the candidate-level checkpoint, a fresh independent Sol xhigh review returned exact CLEAN in round 2 after one fix round. The later merged integration review returned exact CLEAN in round 1 with zero integration fixes.

No schema/dependency/lockfile changes, live provider, real credentials, user DB,
external services, macOS execution or unchanged spike reruns. Snapshot histories
remain unpaginated; event payloads are audit records, not a general projection
rebuild. DMI-012 adds bounded message-search pages separately; it does not paginate
client snapshots. There is no retention/pruning implementation (floor stays zero),
RPC transport/authentication, multi-process scheduler, frontend approval
administration, or new semantic UI framework.

**Accepted integrated checkpoint:** fresh independent Sol xhigh review of the merged
DMI-012/013/014 integration (`uqtozrup`, against `ff0eefbe`) returned exact CLEAN
in round 1 with zero integration fixes. Parent-observed Linux checks pass Rust
1.96.1 fmt, strict workspace Clippy, **425 locked workspace tests**, build and
Unix PTY, plus Rust 1.89.0 `demi-core` **189 tests**. Parent integration added
capability-enforced `Client::search_page` coverage and a runtime/client
summary-selection and durable replay regression. Parent also passed 20
repetitions each of five focused binaries (100 suite runs / 1,280 checks); worker
reports 20 repetitions of 12 suites (**2,660 checks**) as distinct evidence. No
integration failures were observed. Preserve cursor/database/scope binding and
explicit no-authenticated-RPC/no-rebuild limits; DMI-014 does not complete DMI-015.
