# DMI-012 — Searchable context and explicit compaction

**Legacy manual contract / accepted target.** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md) supersedes manual-only compaction, the fixed tiny history window and public CLI search/context as the normal workflow. Target automatic long-context compaction plus optional TUI `/compact` preserves originals and uses nonverbatim, source-bound, branch-relative summaries; summary generation may incur provider usage. Active-path history, not FTS hits or abandoned branches, supplies ordinary model context. Branch navigation preserves prior paths, does not restore files/move jj/replay effects, and execution activation waits for affected workers to finish or explicit user stop. Fresh branch-local worker context is default; imported findings retain provenance. Summaries are not successful tool outcomes, rewritten evidence or filesystem checkpoints. Automatic/lazy text resources need no project trust prompt.

The source/hash/selection API, manual limits, CLI and tests below remain current **legacy** behavior and bounded historical evidence, not prerequisites for the replacement. DMI-031–042/rebaselined DMI-015 must implement/test the new workflow without claiming it delivered here or authorizing live/credential access.

The DMI-012 implementation from isolated workspace `swtsksmt`, based on `ff0eefbe`, is integrated with DMI-013/014 and accepted within its bounded Linux search/manual-compaction scope. Fresh independent Sol xhigh review of the merged integration (`uqtozrup`, against `ff0eefbe`) returned exact **CLEAN** in round 1 with zero integration fixes. Parent-observed combined validation passes at 425 workspace / 189 core MSRV tests plus Rust 1.96.1 fmt, strict Clippy, build and Unix PTY; parent also passed 20 default-parallel repetitions each of five focused binaries (100 suite runs / 1,280 checks). Current database schema is 10 and provider context protocol is v2; summaries remain explicit/manual.

## Boundaries and integration contract

- New host-neutral types/projection code: `crates/demi-core/src/context.rs`. New SQLite-worker implementation: `crates/demi-core/src/store/context.rs`. No changes to `Store` fields, `Work`, `Snapshot`, `Command`, scheduler admission, effect receipts, grant logic, or provider SDK dependencies in core.
- `Store::search_page(SearchRequest) -> SearchPage` is strict root/optional-agent retrieval. `Store::search` remains a capped compatibility first page, including its old empty-result behavior for missing/non-root scopes. Search is owner/kernel retrieval, **never prompt selection**.
- `Store::compaction_source(agent, through)` returns `CompactionSource { basis, messages }`. The caller writes/generates summary text **outside SQLite**, then explicitly calls `compact_context(command_id, basis, text, metadata)`. This atomically persists a new immutable version **and selects it**. It does not invoke any model.
- `Store::context_summary(id)` and `selected_context_summary(agent)` inspect preserved versions/selection. `select_context_summary(command_id, agent, expected_generation, Option<summary_id>)` explicitly reselects or clears a version. `None` clears; it never reconciles, retries, revives or schedules an agent.
- Summary/selection/retention commands share the existing `commands` idempotency-key namespace. Identical repeats return the original object/receipt without events, even after restart or later generation changes. Changed content or cross-command key reuse fails. A repeated old command does **not** restore its former selection.
- `Store::project_context(work, selection)` is the actual runtime path; `runtime.rs` replaces the old direct `provider::project` call with this awaited worker hook. The projection reads selection under live run/generation fencing, validates persisted source, and passes an explicitly selected version to `context::project_summary`. The ordinary `project` function still means no selected summary. Standalone adapters cannot discover selection without a Store; callers needing it must use the Store hook.
- Provider protocol **`CONTEXT_VERSION = 2`** adds `ContextRole::Summary`. Summary format version is separately **1**, with monotonic per-agent `revision`. `demi-provider` renders Summary as explicitly labeled **untrusted user data**, not assistant/verbatim/system history. Rig may coalesce adjacent user messages while preserving content order. Every exhaustive `ContextRole` match in future clients must account for Summary.
- Default scripted providers have no typed model selection and retain their scripted `Work` behavior; selected summaries are consumed by the typed provider runtime/adapter path. No automatic/live provider summary generation or model-facing search/compaction tool was added.
- DMI-014 now exposes bounded search through `Client::search_page`, applying the opaque root capability on the SQLite worker before results (including empty-query responses). This implementation still adds no RPC authorization layer. DMI-013 resources are not automatically selected or injected into this context projection; any consumer must preserve explicit selection, provenance and untrusted markers.

## Search, exclusions, migration and retention

SQLite schema **10**, migrated atomically from existing schema 9 (and through the existing older migration chain), adds `search_retention`, `context_summaries`, `selected_context`, the `searchable_messages` view, and immutability triggers. It rebuilds FTS against the filtered view. A malformed context table causes rollback, preserving schema 9 and its old searchable data. Existing future-schema tests now reject version 11, and migration-to-current assertions expect 10.

FTS5 uses its existing Unicode tokenizer and a quoted **literal token phrase**, not substring/regex/FTS-operator execution. Empty/punctuation-only phrases return no matches. Query UTF-8 is at most **512 bytes**, without NUL. Page limits are **1–100**; keysets are message IDs in ascending order. Pages return `through` (a stable append watermark), `hits`, and nullable `next_after`. Reuse `through` and the last page's cursor to exclude later appends. Root/agent mismatch, non-root scopes, invalid cursors and page limits fail in the strict API. Retention changes are explicit index mutations, so pagination is append-stable, not a snapshot across retention changes.

Only ordinary transcript roles (`user`, `assistant`, `assistant_calls`, `tool_result`) enter the view/index. Private approval request/diff/before-state, closure evidence, events, command bodies, mail duplicates and summaries are not indexed. Ordinary transcript/tool arguments/results remain potentially sensitive; this is **not general secret detection or authenticated ACL enforcement**.

`rebuild_search()` deterministically rebuilds from exactly that view. Message insertion and its FTS trigger are atomic. `set_search_retention(command_id, agent, expected_generation, through_id)` excludes that agent's original messages through an exact existing ID; **0 restores all**. It rebuilds atomically with the policy/event/command update. This operation affects **search only**, not context selection or source availability. It is reversible index retention, **not physical erasure**. Source message and summary UPDATE/DELETE are rejected by SQLite triggers; no purge API, automatic pruning, summary-as-purge approximation, or deletion of source references exists. Rebuild and retention are linear in the eligible index and may block the single DB worker while running; no performance claim is made.

## Exact source and summary contract

A `CompactionBasis` binds agent ID, current generation, exact ordered source IDs, inclusive start/end IDs and SHA-256 of canonical JSON `Vec<Message>` (including IDs/agent/roles/content in the declared struct field order). Format version 1 fixes this encoding. Core reuses the existing locked `sha2 0.10.9` dependency; it does not reimplement hashing.

Sources are a prefix of **original** transcript messages, at most **256 entries / 1 MiB serialized source JSON**. They must end at an assistant answer, not at a tool result or unresolved call. Every historical tool pair inside the prefix must be adjacent and preserve its original single call/result ID correlation. Summaries never recursively summarize summaries: later versions always bind preserved originals. The source export/summary submission can be separated by waits/restart; commit rechecks generation and the complete source prefix/hash, not just the endpoint. Appended suffix messages are allowed; changed/missing/reordered sources and generation changes are not.

Summary text is nonempty UTF-8, at most **8 KiB**, without NUL; the complete labeled JSON summary envelope must fit the existing **12 KiB ordinary-message cap**, so escaping/metadata can reject smaller raw summaries. Metadata contains caller-supplied provenance (256-byte bound), optional provider/model (128 bytes each) and optional token usage. None of this is authenticated model or user-presence proof. CLI local summaries use null model/usage, not fabricated model/token claims. The native caller remains responsible for semantic accuracy and for not putting secrets/private owner data into its own authored summary.

Preparation, compaction and selecting an existing version require Idle/Ready/WaitingInput, matching generation, and no active wait, outstanding native/approval pair, or Intent/Started/Unknown invocation. These guards serialize against claims/effects on the worker. Selection cannot change during a provider/effect turn. Explicit clear is additionally available in fenced NeedsAttention/Cancelled states and leaves those states/effect ambiguity unchanged; this permits offline repair without requiring a scheduling Retry. Clearing does not authorize any effect replay.

At projection, the selected summary must match both persisted originals and frozen `Work` source IDs/content/generation. It becomes the first **Summary** entry, with its version, revision, source range/IDs/hash/provenance/metadata in the labeled envelope. The **entire remaining original suffix**, including exact active tool-call/result pairs and deferred owner/agent mail order, must fit **15 remaining entries / total 64 KiB**. Ordinary 12 KiB and structured native-result 36 KiB envelope / 16 KiB host JSON rules remain. No selected-summary/suffix truncation or replacement with FTS hits occurs. Failure is closed, not fallback to stale or approximate context. Without selection, existing newest-window behavior remains.

Cancellation/interruption/retry generation changes invalidate selected versions even when source bytes are identical. Stale selection stays inspectable but cannot be projected/reselected; the owner explicitly clears it or, once eligible, authors a new generation-bound version. The kernel has no branch-editing API: source immutability plus generation/source validation rejects unsupported offline source changes/branch-like replacement rather than claiming arbitrary branch navigation. SHA-256 is integrity binding, not authenticated storage; a hostile writer replacing the database/schema is outside the trusted-local Store boundary.

## Provider-free CLI workflow

Close the TUI first. The new operations open/migrate the selected DB normally but do not construct credentials, provider/runtime, recover, schedule, approve or execute effects.

```sh
# Exact immutable source and expected generation/hash, with originals for inspection.
demi --db FIXTURE_DB context source AGENT_ID THROUGH_ASSISTANT_ID > source.json
# Write summary.txt locally after inspecting source.json. This is not model output.
demi --db FIXTURE_DB context compact COMMAND_ID --source source.json \
  --summary summary.txt --provenance owner/local-v1 --confirm
# Inspect the immutable selected version and the current agent generation/state.
demi --db FIXTURE_DB context selected AGENT_ID
demi --db FIXTURE_DB context state AGENT_ID
# Select an existing eligible version, or explicitly clear by omitting --summary.
demi --db FIXTURE_DB context select SELECT_ID AGENT_ID GENERATION \
  --summary COMMAND_ID --confirm
demi --db FIXTURE_DB context select CLEAR_ID AGENT_ID GENERATION --confirm
# Search emits one escaped JSON page, not prompt content.
demi --db FIXTURE_DB search ROOT_ID 'café' --agent AGENT_ID --limit 20
demi --db FIXTURE_DB search ROOT_ID 'café' --after CURSOR --through WATERMARK --limit 20
# Search-only exclusion; this is not source deletion or summary removal.
demi --db FIXTURE_DB context retain-search RETENTION_ID AGENT_ID GENERATION THROUGH_ID --confirm
demi --db FIXTURE_DB context rebuild-search --confirm
```

`search` output changes from human lines to a JSON page with explicit cursors. The old Rust `Store::search` result shape is unchanged. Source JSON input is bounded to 2 MiB (allowing pretty JSON around the 1 MiB canonical source); summary input is bounded to 8 KiB. Content stays in explicitly named local files, not summary argv. Context and paged-search parser/database/operation errors are fixed ASCII; final reporting uses Display only, including with environment-enabled backtraces. Command-aware parser detection handles malformed prefixes and invalid UTF-8 without treating command names used as data/DB paths as requests. Context output failure tells the owner to inspect saved state before resubmitting; a summary may already be committed. Existing Write/TUI parser and help behavior remains. No new authenticated transport or secret channel is claimed.

## Candidate validation

Focused observed results: **15 core context tests**, **2 real env-cleared CLI subprocess tests**, and **1 loopback OpenAI wire test** pass. These use temporary databases/files and locally authored deterministic summary text only. No live provider, external network, real credential inspection or user workspace was used.

Initial worker-observed Linux validation (before review R1's correction below) passed:

| Command | Result |
|---|---|
| `cargo +1.96.1 fmt --all -- --check` | Pass |
| `cargo +1.96.1 clippy --workspace --all-targets --locked --offline -- -D warnings` | Pass |
| `cargo +1.96.1 test --workspace --locked --offline` | **380 passed**, 0 failed (baseline ledger: 362; 18 added) |
| `cargo +1.96.1 build --workspace --locked --offline` | Pass |
| `cargo +1.89.0 test -p demi-core --locked --offline` | **177 passed**, 0 failed (baseline ledger: 162; 15 added) |
| 20 default-parallel repetitions of both context integration binaries + new loopback wire test | **360 focused checks passed**, 0 failed (15 core + 2 CLI + 1 wire per repetition) |

Logs: `/tmp/dmi012-clippy.log`, `/tmp/dmi012-workspace-tests.log`, `/tmp/dmi012-build.log`, `/tmp/dmi012-msrv-tests.log`, `/tmp/dmi012-repeats.log`. PTY integration is left to the coordinator. macOS and unchanged standalone spikes were not run; shared Unix/host-neutral source is not an observed macOS execution claim.

Development corrections: two initial new fixtures assumed one generation increment for interrupt+Retry (actual two) and omitted required native `max_bytes`; corrected fixtures passed. A wire fixture initially expected two adjacent user messages; Rig coalesces them, so the test now checks actual user role, provenance and summary-before-question order. The first full run exposed a compatibility regression: strict `search_page` root validation leaked into the legacy `Store::search(child_id, ...)` empty-result contract used by an unchanged owner privacy fixture. The wrapper now preserves that original contract with explicit regression assertions; the strict new API remains strict. No unrelated provider-loopback intermittency is diagnosed or fixed by this work.

### Review round 1 — R1 CLI error-boundary correction (worker evidence)

R1 identified that `context::run` fixed only errors after Store open, while `main` omitted context/search from parser sanitization, database mapping and Display-only final reporting; paged search also returned dynamic Store errors directly. The fixer independently reproduced this in temporary databases before changing production code. Five new subprocess regressions failed (**2 prior tests passed / 5 new tests failed**). A separate env-cleared reproduction observed:

- Corrupt DB `context selected`: **3,310 stderr bytes**, including the private DB path, SQLite cause chain and backtrace.
- Malformed `context source` endpoint: **132 stderr bytes**, including `PRIVATE_SOURCE_ID_MARKER`.
- A **41,675-byte** invalid endpoint: **41,783 stderr bytes**, including its private marker. These are this fixer's observed sizes, not the reviewer's separate measurement.
- Paged search for an unknown private root ID: **3,141 stderr bytes**, including that ID and a backtrace.

`main.rs` now reuses the existing command-aware detector for context/search, maps their DB-open failures to fixed errors, maps search operation/output failures to fixed text, and uses Display-only final reporting for both commands. No Store/runtime/provider/effect behavior changed. `tests/context.rs` reuses its workflow/fixture helpers with bounded subprocess wait/kill/reap, concurrent memory-bounded drains, and typed pre-operation `WouldBlock` Store-open retry only; no command or effect is retried. The five new tests cover all context command DB failures and paged search; owned/corrupt/unopenable/non-UTF-8 private DB paths; malformed, missing-confirmation, invalid-confirmation, invalid-UTF-8 and malformed-prefix argv; command names as data/DB paths; help/version preservation; unknown IDs, query/cursor/limit denials; and `/dev/full` after summary commit plus failed search output. Failure assertions require exact fixed ASCII stderr **at most 256 bytes**, empty stdout, and expected exit status. Subprocess environments are cleared and exercise `RUST_BACKTRACE`/`RUST_LIB_BACKTRACE` as `1` and `full`.

Final fixer-observed Linux checks after R1:

| Command / scope | Result |
|---|---|
| `cargo +1.96.1 fmt --all -- --check` | Pass |
| `cargo +1.96.1 clippy --workspace --all-targets --locked --offline -- -D warnings` | Pass |
| `cargo +1.96.1 test --workspace --locked --offline` | **385 passed**, 0 failed (5 R1 tests added) |
| `cargo +1.96.1 build --workspace --locked --offline` | Pass |
| `cargo +1.89.0 test -p demi-core --locked --offline` | **177 passed**, 0 failed |
| 20 default-parallel repetitions: context CLI (7), accepted approval-closure CLI (12), Write handoff/product CLI (16), core context (15), loopback summary wire (1) | **1,020 checks passed**, 0 failed |

A final direct reproduction with full backtraces enabled now emits **36 / 46 / 46 / 31 bytes** respectively, without any private marker, cause chain or backtrace. Logs: `/tmp/dmi012-r1-regressions.log`, `/tmp/dmi012-r1-reproduction.log`, `/tmp/dmi012-r1-fixed-reproduction.log`, `/tmp/dmi012-r1-focused.log`, `/tmp/dmi012-r1-fmt.log`, `/tmp/dmi012-r1-clippy.log`, `/tmp/dmi012-r1-workspace-tests.log`, `/tmp/dmi012-r1-build.log`, `/tmp/dmi012-r1-msrv-tests.log`, `/tmp/dmi012-r1-repeats.log`. No Rust test/tool failures were observed after the correction; a final evidence-size assertion caught a draft input-size arithmetic error, corrected to 41,675 bytes above. Previously recorded unrelated intermittency remains undiagnosed. No live provider, external network, real credential inspection or user workspace was used. Full provider tests used loopback fixtures only. PTY remains for the coordinator; macOS and unchanged spikes were not run. This records fixer evidence before candidate re-review. A fresh independent Sol xhigh candidate review subsequently returned exact CLEAN in round 2 after this one fix round; the later merged integration review returned exact CLEAN in round 1 with zero integration fixes.

### Acceptance coverage

- Search: Unicode/diacritics/non-Latin/punctuation/quotes/empty/operator-looking phrases; duplicate content with distinct IDs; multiple roots and optional agent; cursor/limit/query byte boundaries and append watermark.
- Storage: v9 backfill; malformed migration rollback with old FTS retained; index-loss/rebuild; search-only retention/restoration/reopen; immutable source/summary UPDATE/DELETE rejection; no summary/private event/legacy-private-role indexing.
- Compaction: exact IDs/range/hash/metadata/version/revision; restart; same/conflicting and concurrent duplicate commands; cross-command keys; source/agent/generation/metadata denials; cross-agent selection; unsupported offline source tamper; explicit clear without scheduling.
- Projection: exact 256-source/1 MiB source boundary; 8 KiB Unicode summary; 12 KiB ordinary input; exact 16-entry and 64 KiB total allocation; failure rather than dropping a selected summary/suffix; original active native pair ID/text/order and deferred owner/agent mail provenance; private approval/closure exclusions; unselected summary and unrelated FTS hit absence; actual runtime and actual loopback adapter/wire use.

## Remaining bounded limitations / accepted status

This is intentionally **manual/explicit compaction**, not an automatic summarizer or general history-retention system. One selected prefix version per agent, no multi-chunk/nested summaries, at most 256 source entries/1 MiB; very long histories exceed this legacy API's scope. ADR-0005 requires automatic branch-relative compaction rather than making users author/chunk source files as the normal workflow. No UI compaction action, semantic summary quality proof, benchmark, online revocation/RPC authentication, branch editor, source purge, encrypted database, or generic sensitive-text redactor is added. DMI-014 snapshots still load complete transcript/mail history; bounded search pages do not paginate snapshots.

The parent-observed combined Linux integration passes Rust 1.96.1 fmt, strict workspace Clippy, **425 locked workspace tests**, build and Unix PTY; Rust 1.89.0 `demi-core` passes **189 tests**. No integration failures were observed. Parent integration added a client-scope regression for empty and paginated search and a runtime/client summary-selection plus durable-replay regression. Worker-reported 20 repetitions across 12 focused suites (**2,660 checks**) are distinct from parent full-validation and repeat evidence. Each candidate received exact Sol xhigh CLEAN in review round 2 after one fix round; the merged integration separately received exact Sol xhigh CLEAN in round 1 with zero integration fixes. This accepts DMI-012 only within the documented bounded contract; DMI-015 and full MVP completion remain pending.
