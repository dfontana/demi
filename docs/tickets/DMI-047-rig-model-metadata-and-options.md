# DMI-047 — Rig model facts and frozen thinking options

- **Phase / priority:** Phase 1 bounded dependency reuse / P1
- **Status:** Planned — source-inspected design only; no implementation or provider-control support is claimed
- **Depends on:** [DMI-043](DMI-043-codex-subscription-authentication.md), [DMI-033](done/DMI-033-model-pool-and-session-defaults.md)
- **Design:** [ADR-0004](../decisions/0004-dependency-reuse-and-rig-gate.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md)

## Deliver and boundary

Use the already pinned Rig 0.44.0 model catalog as a **versioned source of model facts**, not as Demi's eligibility registry or selection policy. Carry a supported, explicitly requested thinking level through a frozen, host-neutral provider contract into the actual request. Unsupported or unverifiable controls fail before dispatch; they must not disappear between selection, assignment pinning, context preparation, intent, and wire encoding.

This is a future bounded feature, not authorization to implement it in this planning revision. DMI-043 currently rejects every explicit thinking value, including `off`. Keep that truthful until this complete path is implemented and validated. DMI-015's integrated acceptance, provider expansion, real login, live provider calls, and credential inspection remain separately unauthorized.

## Inspected APIs and exact replacement targets

Source evidence is `rig-core` **0.44.0** in the Cargo registry. Paths below are relative to that crate; production targets are repository paths. No Rig upgrade is required.

| Demi source target | Rig API / required change |
|---|---|
| `crates/demi-provider/src/model_pool.rs`: `ModelPoolConfig::build_router`, `EligibleModelDescriptor`, `EligibleModel`, snapshot construction | Project `catalog::Catalog::builtin().get(...)` or exact `Catalog::resolve(...)` into the existing eligible descriptors. `ModelSpec` supplies optional `context_window`/`max_output_tokens`, `ReasoningSupport`, modalities, tools, deprecation and optional list pricing. Start with context and thinking facts only; do not copy the whole catalog into another authoritative registry. |
| `crates/demi-provider/src/model_pool.rs`: `ThinkingLevel`, `ModelSelection::provider_selection`, constraint checking | Keep Demi's resolver, aliases, heuristic tiers, default/cheap presets, session overrides and exact pin restore. Replace the unconditional wire-cannot-carry-thinking rejection with construction of a neutral frozen configuration **only after** support is established. |
| `crates/demi-provider/src/routing.rs`: `resolve`, `selection_for_work`, `validate_task_model`, `task_model_catalog` | Resolve identity and controls once, expose only end-to-end supported levels, and route from the frozen request. An adapter merely knowing an effort word is insufficient. Never reread a mutable preset at dispatch. |
| `crates/demi-core/src/provider.rs`: `ProviderRequest`, `ProviderTurn`; `crates/demi-core/src/runtime.rs`: `Provider` selection boundary and `reconcile_and_schedule` | Add a bounded Demi-owned options value (finite thinking enum, no SDK types or arbitrary provider JSON) alongside identity in the resolved per-turn configuration. Freeze both together before context preparation/intent; include options in the request and durable provider-turn observation. `ProviderSelection` remains provider/model identity, not a settings side channel. |
| `crates/demi-core/src/store/ledger.rs`: `prepare_provider_invocation`, provider-turn decode/write; `crates/demi-core/src/store/compaction.rs`: `prepare_context`, `Job`, `begin_context_compaction`; `crates/demi-core/src/store/context.rs` and `crates/demi-core/src/context.rs`: projection | Persist and validate the same effective options before external work, including summarizer calls. Reusing an invocation ID with different options must fail. Do not persist only the model while executing unrecorded thinking settings. Adapt targets if a separately accepted runtime split has moved them; do not duplicate their logic. |
| `crates/demi-core/src/tasks.rs` and `crates/demi-core/src/store/tasks/`: task model records and reuse | Preserve the requested/effective control in the exact durable task pin; reuse and reopen revalidate it without fuzzy identity substitution or silently dropping a level. Existing `TaskModel.thinking` alone is not wire support. |
| `crates/demi-provider/src/lib.rs`: `OpenAiProvider::invoke`/`invoke_inner`; `crates/demi-provider/src/codex.rs`: `CodexProvider::invoke` | Map the frozen neutral value to `completion::GenerationOptions::reasoning`, `Reasoning::Off` or `Reasoning::Effort(Effort::{Minimal,Low,Medium,High,XHigh,Max})`, then `CompletionRequest::options`. Use `OnUnsupported::Error`, never `Ignore` or raw-JSON effort injection. Keep request bounds, secret-safe errors, deadline and no-retry behavior. |

Relevant Rig files are `src/catalog/{mod.rs,spec.rs,row.rs,models.json}`, `src/completion/options.rs`, `src/providers/openai/options.rs`, and `src/providers/chatgpt/mod.rs`. `ModelSpec::validate(&GenerationOptions)` checks catalog reasoning/cache constraints; it does **not** certify account entitlement, endpoint support, or every request combination. Rig's OpenAI encoder maps Chat Completions effort to `reasoning_effort`; its Codex Responses encoder maps it to `reasoning.effort`. The latter explicitly describes its knowledge as Codex CLI requests/recorded echoes, not a public backend guarantee.

## Fact provenance and supported-control rules

1. **Configured eligibility stays authoritative.** Intersect configured identities with installed/enabled Demi adapters exactly as DMI-033 does. A Rig catalog row neither installs an adapter nor proves credentials, entitlement, availability, measured intelligence or cheapness. Do not enumerate Rig's other providers as usable Demi models.
2. **Keep provider identities distinct.** Demi `openai/<id>` uses the `openai` facts; Demi `openai-codex/<id>` uses Rig's `chatgpt` facts through an explicit metadata-only mapping. The inspected built-in data has a `chatgpt` section, not `openai-codex`. Never fall back to `openai` facts or credentials for a missing subscription row, or rewrite a durable canonical identity to Rig's vendor name.
3. **Exact, attributable facts.** Use exact model IDs; `Catalog::find` strips dated suffixes and is not evidence that the requested exact model has those facts. Unknown, zero or invalid context limits stay unknown. Record fact source/version (`rig-core 0.44.0`, exact catalog key) and distinguish a user-supplied context override. An explicit configured context value wins and is labeled user-supplied, not provider-verified; omitted values may use a positive exact catalog value. Missing/conflicting facts must not be presented as remotely verified certainty.
4. **Advertise the intersection.** Thinking support is the intersection of an exact model fact, installed adapter/endpoint support and the controls Demi can freeze and encode. `ReasoningSupport.supported` alone is not a list of levels. Honor its actual `levels` and `can_disable`; an empty levels list is not permission to invent efforts. `off` requires a supported disable control, not omission on a non-reasoning model. No approximation such as `max` → `xhigh`, effort → token budget, or an unknown-model fallback.
5. **Validate the complete request.** Apply `ModelSpec::validate` and retain Rig's strict wire checks for the selected endpoint with the actual advertised tools. For example, some OpenAI Chat Completions combinations require reasoning off to use tools; do not disable tools or switch endpoints to make a requested level appear successful. Reject unsupported combinations before HTTP. An unknown catalog model may remain eligible with no requested thinking, but an explicit control without sufficient support evidence fails.
6. **No default-invention.** No thinking request means leave the provider default unset. Do not turn catalog `reasoning.default` into an implicit user request. Do not expose unrelated generation options, reasoning text, arbitrary provider options or hidden chain-of-thought storage as part of this ticket.
7. **Durability includes options.** Freeze foreground/worker options and record them with the actual billable intent, before auth refresh/network. A subsequent preset/configuration change cannot retarget an in-flight request or existing worker. Automatic/focused compaction must also have explicit effective settings recorded, not privately read defaults. Reopen stays paused; unavailable pinned settings fail visibly, and Retry creates a new linked attempt while retaining old Unknown settings/evidence.

The context-budget calculation remains a heuristic: catalog token limits do not make Demi's byte/token estimate, headroom or monetary limits exact. Changing selection tiers, fuzzy matching, advisor escalation, or the meaning of cheap is outside this ticket.

## Incremental cost and deletion proof

- Catalog and generation-options APIs already exist in pinned `rig-core`; require **no new crate, provider, auth flow or runtime service**. Do not enable Rig agent/derive features or add a catalog downloader/refresh daemon.
- Added application cost is a small metadata projection/provenance representation and provider-option mapping. Added core cost is the neutral frozen options contract, serialization/storage and propagation through ordinary and maintenance requests. Count all touched constructors/fixtures, durable bytes, direct/transitive dependency and feature changes, and measured test/build impact; do not call the contract change free.
- Record a before/after inventory of the unconditional rejection/empty capability paths removed from `model_pool.rs` and `routing.rs`, plus new adapter glue. Retain necessary unsupported checks rather than deleting validation to improve a line count. The policy resolver and pinning machinery are **not** claimed deletions.
- Publish production code/schema additions and deletions separately from tests/docs, explaining why the added feature contract is smaller than a second hand-maintained model-facts/options table. Do not claim an overall net deletion without counts. If pinned APIs cannot honor a level/endpoint combination, leave it unsupported with evidence rather than wrapping a silent fallback.
- Any persisted format change is breaking under ADR-0005: no old-format migration, conversion or automatic deletion. Same-version option persistence/restart correctness remains mandatory; core MSRV remains 1.89 and Rig-free.

## Acceptance and deterministic validation

- Fixture catalog projections cover exact OpenAI/ChatGPT identities, unknown IDs, dated/case mismatches, missing/zero facts, configured overrides with provenance, and the absence of account/price/quality claims. The eligible pool and default/cheap/relative-selection policy remain DMI-033's.
- Every thinking enum value is tested as accepted **or explicitly rejected** for each supported endpoint/model fixture. For accepted values, owned loopback request captures assert the exact serialized effort field and value. Rejected values/combinations make zero auth/provider requests and do not silently drop a control. Test unsupported `off`, `minimal`, `max`, unknown/budget-only models, and tool/effort conflicts.
- Actual Runtime tests prove one resolved identity/options snapshot reaches durable intent, adapter request and provider-turn record. Gate the first request, change a session preset, and prove it remains unchanged; a later foreground turn may change while an existing worker pin does not. Cover summarizer settings as well as ordinary turns.
- Reopen disposable current-format state paused after intent/start/outcome, retaining effective options and Unknown observations without replay. Exact pin revalidation fails if the capability disappears; explicit linked Retry does not rewrite the old invocation. Existing call/result IDs, run/generation/branch fencing, cancellation/join and safe diagnostics still pass.
- Extend `crates/demi-provider/src/model_pool.rs` tests, `crates/demi-provider/tests/routing.rs`, `crates/demi-provider/tests/provider.rs`, `crates/demi-provider/src/codex/{tests.rs,runtime_tests.rs}`, and applicable core ledger/task/compaction regressions. No credentials, external network or real user state.

Run and record all six project checks on an authorized implementation; these are **future commands, not planning-revision test results**:

```sh
cargo +1.96.1 fmt --all -- --check
cargo +1.96.1 clippy --workspace --all-targets --locked -- -D warnings
cargo +1.96.1 test --workspace --locked
cargo +1.96.1 build --workspace --locked
python3 scripts/smoke_tui.py
cargo +1.89.0 test -p demi-core --locked
```

Linux/macOS are the only targets. Record the actual host and any untested macOS behavior; no parity or live-provider certification follows from fixture success.

## Non-goals and next action

No new provider/catalog service, entitlement probe, model-selection rewrite, benchmark, price accounting, spending cap, arbitrary options bag, Rig types in core, Rig runner, compatibility shim, migration or real-account smoke. Before implementation, complete DMI-043's separate acceptance and freeze the small neutral options/storage design and exact endpoint support matrix. This Planned ticket itself changes no runtime support or authorization.
