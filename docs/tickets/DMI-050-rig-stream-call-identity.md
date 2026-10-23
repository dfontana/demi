# DMI-050 — Rig typed stream/call identity

- **Phase / priority:** Phase 1 bounded dependency reuse / P1
- **Status:** Planned — source-inspected proposal; no implementation, reproduced defect or validation result is claimed
- **Depends on:** [DMI-043](DMI-043-codex-subscription-authentication.md) acceptance; rebase onto its final source, including any overlapping fixes
- **Design:** [ADR-0004](../decisions/0004-dependency-reuse-and-rig-gate.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md)

## Deliver and boundary

Replace redundant inbound stream bookkeeping in `demi-provider` with already pinned Rig **0.44.0** typed call provenance and part lifecycle. Reject Rig-issued local identities, associate strict raw arguments with their ended call rather than final-list position, and retain wire checks where normalization loses evidence. Rig remains low-level provider plumbing, never the durable loop or tool executor.

Scope is `crates/demi-provider/src/{lib.rs,transport.rs,json.rs}` and provider fixtures: `tests/{provider.rs,support/}` and `src/codex/{tests.rs,runtime_tests.rs}`. No `demi-core`, database, auth/cache, routing, model-policy or frontend changes; no dependency/feature upgrade, fork, or required upstream fix. DMI-015 acceptance and live-provider certification are separate. This Planned ticket authorizes no implementation or experiment execution now.

## Locally verified API and replacement targets

Paths in this table are relative to locally installed `rig-core-0.44.0`, not an unverified future API.

| Verified Rig surface / behavior | Demi replacement or necessary limit |
|---|---|
| `src/completion/message/identity.rs`: `message::CallId::{Provider,Local}`, `is_local()`, `provider()`, `wire()`, `from_wire()`; `ProviderCallId::as_str()` | `wire()` also renders a local UUID: string syntax cannot establish provider provenance. Reject `is_local()` before extraction; retain bounded ID syntax/secret checks. A provider-issued UUID-shaped ID remains valid. `ProviderCallId` proves only nonemptiness, not valid wire syntax or authority. |
| `src/streaming/event.rs`: `StreamEvent::Arguments { part, json }`, `End { part, content }`, `Part::index()`; `message::AssistantContent::ToolCall` | Bind each raw buffer to the exact ended `ToolCall` using its `part` and typed `CallId`; compare `ToolFunction::arguments_value()` only for that identity. Replace `lib.rs::invoke_inner`'s numeric-part sort plus positional `.next()` pairing against `final_response.tool_calls()`. |
| `src/operation/completion.rs`: internal `distinct_call_id` generates `CallId::Local` for absent/duplicate IDs; `Out::order_by_index()` affects final choice ordering | Typed provenance can replace redundant missing/duplicate-ID reconstruction, not every malformed-envelope guard. Part positions are not a promise of final call iteration order. |
| `src/providers/openai/wire/chat.rs`: `ChatDecoder::eof` finishes after a finish reason without requiring `[DONE]`; Responses `streaming.rs` calls `out.order_by_index()` | `transport.rs::CallIds::push` checks pending Chat IDs at `[DONE]` only. EOF and reversed output-index arrival are **candidate regression cases**, not reproduced bugs or proof of real backend emission. |
| `src/completion/history.rs`: internal `Renamed`; Chat `wire/chat.rs` and Responses `responses_api/wire.rs` implement `normalize_tool_call_id` | Historical repeats are counter-renamed; OpenAI Chat IDs can be cut to 40 characters and Responses IDs normalized/cut to 64. Typed inbound provenance alone does **not** remove outbound repair. |

## Regression-first sequence

1. Start only after DMI-043 acceptance; freeze/rebase onto its accepted source and inventory any overlapping fixes. Run candidate fixtures against that actual baseline before attributing a failure to this ticket. If already fixed, preserve the coverage and document the overlap; do not manufacture a failing baseline.
2. **Missing-ID Chat completion:** stream a named call with complete `{}` arguments, no provider ID, `finish_reason:"tool_calls"`, then clean HTTP EOF without `[DONE]`. Pair it with a valid provider-ID control and `[DONE]` variants. Establish what pinned Rig actually accepts/emits and what Demi rejects, including `finish()` errors and typed `is_local()` values. Missing/local receipts must never reach a successful durable response.
3. **Responses ordering:** announce valid, distinct calls at `output_index:1` then `0`, interleave different arguments, complete both and supply a consistent `response.completed` output in index order. Capture typed part IDs, End identities and final call order; first establish whether this is a supported valid sequence for the pinned decoder and Demi's envelope contract. If valid, require exact ID/name/argument association and preserve final response order; if not, record why and retain fail-closed behavior. Do not infer a product defect from a synthetic malformed sequence.
4. Use owned loopback fixtures to distinguish baseline acceptance, deliberate denial, truncation and actual misassociation. Any claimed fix needs a deterministic failing-before/passing-after test on the relevant source, or a narrowly isolated counterfactual reverting that fix; static inspection alone is not reproduction.
5. Implement the bounded replacement only after those observations. Continue honoring errors from `stream.finish()` and stop reasons; an End event is not a completed provider turn or permission to execute a tool.

## Required implementation contract

- Keep one bounded raw-argument buffer per live typed part. At `End { part, content: AssistantContent::ToolCall(call) }`, reject local IDs, validate raw JSON, and attach it to that exact call identity. Match finalized calls by identity, not numeric part order, End arrival order, equal argument values or a lossy positional zip. Require one-to-one correspondence, no orphan buffers/ended calls or unresolved parts, and no duplicate receipts in one response. Do not reconstruct a second provider fold/transcript.
- Keep `json::parse_object`'s raw duplicate-key rejection at every nesting level, full-input consumption, object-only parsing and equality with Rig's parsed arguments. Rig's `Value` is not evidence that duplicates never existed. Cover snapshot-only Responses and completion-supplied arguments; no-delta cases must not bypass raw validation or invent `{}`.
- Reject `CallId::Local` through the typed API on End/final paths, including IDs Rig synthesized for duplicate wire receipts. Do not detect local provenance with UUID/prefix heuristics. Validate provider identity, name and secret exclusion before producing Demi's neutral `ProposedToolCall`.
- Minimize `transport.rs::CallIds` only where typed events prove equivalent denial. Keep a narrow original-wire guard for information Rig erases: non-string/invalid IDs, conflicting IDs on one wire index, malformed call/index shapes and Responses snapshot receipt inconsistencies as applicable. Test each retained or removed check. Terminal/EOF safety must not depend solely on `[DONE]`; typed provenance is not a replacement for raw evidence that never survives decoding.
- Preserve all existing budgets: 128-KiB raw wire and decoded stream bounds, 8,192 events, 16 calls, 16-KiB normalized arguments, 64-KiB result, 1-MiB outbound request before/after repair and the 90-second deadline. Keep secret-safe bounded error classification, usage, cancellation/drop disconnect and no implicit retry/provider fallback.
- **Retain outbound repair by default:** `BoundedHttp::preserve_ids`, Chat's occurrence-based `send_streaming` repair and `repair_responses_ids`. Removal is permitted only with captured actual outbound requests proving exact provider-ID call/result round trips on both routes for repeated historical IDs, alias collisions and 40/64/128-character boundaries. Preserve occurrence pairing, request bounds and deep-schema handling. If pinned Rig still rewrites IDs, retain the smallest proven repair and document the constraint; upgrading Rig/upstream work is not an acceptance dependency.
- Preserve host-neutral response types and existing intent-before-network, run/generation fencing, atomic call/result pairing, paused reopen and Unknown/no-replay behavior through existing Runtime tests. No Rig type enters core; no new execution or authority path.

## Cost/deletion evidence

The inspected baseline has **three inbound validation sites**: (1) `CallIds` with a second `SseFramer`, `by_index` and `seen`; (2) raw buffers sorted into a positional iterator; (3) final ID/name/duplicate and argument checks. It also has **two outbound repair paths** (Chat and Responses). These are code-shape counts, not three proven bugs.

Record the accepted post-043 baseline and final counts separately: production lines added/deleted, inbound validation sites, independent identity maps/framers, raw buffers, positional joins and outbound repair paths; list tests/docs separately. Target **zero positional joins**, one typed part→ended-call association and one provider-provenance decision shared by normalization, with only evidence-required wire guards remaining. Raw JSON validation stays; outbound repairs may remain **2 → 2**. Quantify residual glue and dependency/feature delta (expected zero). Moving checks, weakening validation or adding a facade is not deletion; report the actual layer reduction or bounded correctness benefit without claiming unmeasured net simplification.

## Acceptance and deterministic validation

- Extend existing fragmented/interleaved, malformed-identity, strict-JSON and Codex snapshot fixtures. Cover missing/empty/non-string IDs, same-response duplicates, changing IDs per index, valid provider UUIDs, malformed indices, EOF with/without finish reason and `[DONE]`, reverse output indices, distinct and identical argument objects, terminal-only snapshots and oversized input. Assert exact association or explicit safe denial; no successful partial response or tool dispatch on invalid identity.
- Keep `fragmented_interleaved_calls_usage_and_stable_result_identity_no_loop`, `partial_finish_and_malformed_tool_identity_never_commit`, `large_native_pair_reaches_local_transport_intact_and_invalid_context_stays_local`, `completed_pair_preserves_deep_schema_and_exact_ids_on_wire`, `canonical_subscription_wire_usage_redaction_and_tool_result_identity` and `malformed_snapshot_receipts_and_oversize_streams_fail_closed` passing (adapt names only if DMI-043 moved them). Assert exact captured outbound call/result IDs, not merely equality of Rig-renamed aliases.
- Exercise actual Runtime intent/outcome and restart fixtures, plus cancellation/deadline/late-result fencing. Use disposable directories/databases, synthetic credentials and owned loopback/in-process fixtures only: no live credentials, credential inspection, login, external network, real provider or user state. Linux/macOS only; record actual host coverage and untested/fail-closed gaps, not parity.

Run and record these **six future implementation checks**; none was run as evidence for this Planned ticket:

```sh
cargo +1.96.1 fmt --all -- --check
cargo +1.96.1 clippy --workspace --all-targets --locked -- -D warnings
cargo +1.96.1 test --workspace --locked
cargo +1.96.1 build --workspace --locked
python3 scripts/smoke_tui.py
cargo +1.89.0 test -p demi-core --locked
```

## Non-goals and next action

No Rig agent runner, custom SSE decoder, generalized lifecycle framework, provider expansion, dependency upgrade/upstream prerequisite, core/schema change, compatibility shim or migration. After DMI-043 acceptance and separate authorization, freeze its resulting stream code, characterize both candidate cases with valid controls, then remove only bookkeeping whose replacement is proven.
