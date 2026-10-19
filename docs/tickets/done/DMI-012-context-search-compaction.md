**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence.

# DMI-012 — Searchable contexts and safe compaction

- **Phase / priority:** 1 MVP / P0
- **Status:** Done — accepted bounded Linux search and explicit/manual context-summary contract; not full DMI-015/MVP completion
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-003](DMI-003-foundation-validation.md)
- **Design:** [Architecture](../../ARCHITECTURE.md), [ADR-0002](../../decisions/0002-durability-and-effects.md)

## Deliver

Provide root-scoped searchable conversation/context using SQLite FTS5 or a measured alternative, and a versioned compaction projection for context windows. Search is user/kernel retrieval; it must not silently select prompt context. Preserve immutable source messages and references for every summary.

## Acceptance

- FTS/index updates are atomic with message persistence or can be deterministically rebuilt; migrations, backfill and delete/retention behavior are covered.
- Search supports bounded pagination, Unicode queries, root/agent scope and sensitive-text exclusions.
- Provider context is constructed from the active transcript/mail and explicit versioned summaries, not arbitrary FTS hits or abandoned branches.
- Compaction preserves source range/IDs, summary version, model/token metadata where available; summaries are not represented as original verbatim text.
- Context construction has deterministic tests for restart, branch/source changes and boundary-sized inputs.

## How to test

Round-trip DB reopen and FTS rebuild; query Unicode, punctuation, empty terms, duplicate messages and multiple roots. Force compaction then compare source references and assert that an unrelated search hit never appears in provider context.

## Accepted implementation evidence

See the [context/compaction contract, CLI workflow, evidence and limitations](../../research/context-compaction.md). The merged DMI-012/013/014 integration (`uqtozrup`, reviewed against `ff0eefbe`) received fresh independent Sol xhigh exact CLEAN in round 1 with zero integration fixes. Parent-observed validation passes at 425 workspace / 189 core MSRV tests plus fmt, strict Clippy, build and Unix PTY. DMI-012 is accepted within the exact search/manual-compaction limits below; it does not mean automatic summarization or full MVP completion.

- Schema **10** atomically migrates/backfills FTS from a filtered transcript view; source/summary mutation and deletion fail closed. Explicit search-only retention/restoration never purges originals or changes selected context.
- Literal Unicode phrase search has root/optional-agent scope, 512-byte query bounds, 1–100-entry keyset pages and an append watermark. Private approvals/closure evidence/events/mail duplicates/summaries are excluded.
- Explicit caller-authored summaries bind original source IDs/range/SHA-256/generation, format version 1, per-agent revision, provenance and optional model/token metadata. Original messages are immutable; no provider is automatically invoked.
- Provider context protocol **v2** includes explicitly selected Summary entries as untrusted non-verbatim data. The actual runtime uses the fenced Store projection and the OpenAI adapter preserves that distinction on loopback wire. Active original tool pairs and deferred mail remain ordered; stale source/generation or insufficient exact suffix capacity fails closed rather than retrieving FTS hits/truncating selected summaries.
- Offline `context source/compact/selected/state/select/retain-search/rebuild-search` and paginated `search` CLI operations are available without provider/recovery/scheduling.
- Initial candidate validation before review R1: Rust 1.96.1 fmt, strict workspace Clippy, **380 locked workspace tests**, build; Rust 1.89.0 **177 core tests**; **20 focused repetitions / 360 checks**. Eighteen tests added: 15 core, 2 CLI subprocess, 1 loopback wire. One full-run legacy-search compatibility regression was corrected and documented. These candidate-local totals are historical, not the combined integration totals.
- R1 fixer independently reproduced private parser/DB-open/search errors and environment-enabled backtraces with **five failing subprocess regressions**. Context and paged search now share command-aware fixed parser/DB errors and Display-only final reporting; search operation/output errors are also fixed. Coverage includes invalid UTF-8, malformed prefixes/confirmation, private corrupt/owned DBs, roughly 40 KB argv, and failed stdout after a committed summary without resubmission. Final fixer-observed validation: Rust 1.96.1 fmt/strict workspace Clippy/**385 locked tests**/build; Rust 1.89.0 **177 core tests**; **20 repeated focused/accepted-Write suites / 1,020 checks**, all passing after correction. See [R1 measurements, scope and logs](../../research/context-compaction.md#review-round-1--r1-cli-error-boundary-correction-worker-evidence). This was fixer evidence before review, not the merged-integration acceptance evidence. The candidate received exact CLEAN in round 2 after this one fix round; the later fresh merged-integration Sol xhigh review returned exact CLEAN in round 1 with zero integration fixes. No live provider/real credentials/external network/user workspace; no macOS/spike execution.

**Bounded limits:** one selected original-prefix summary per agent, 256 source entries / 1 MiB canonical JSON, 8 KiB summary within a 12 KiB labeled envelope; exact remaining suffix must fit the existing 16-entry / 64 KiB context and native-pair constraints. No automatic summarizer, multi-chunk/nested compaction, source purge, arbitrary branch editor, UI action or authenticated RPC surface. Search retention is not privacy erasure. DMI-014 integration adds `Client::search_page` with worker-side capability enforcement; the parent-observed combined validation is 425 workspace / 189 core MSRV tests plus fmt, strict Clippy, build and Unix PTY. The merged integration review is exact CLEAN in round 1 with zero fixes, and parent-observed combined validation passes at 425 workspace / 189 core tests plus 100 focused-suite runs / 1,280 checks. This ticket completes its bounded search/manual-compaction contract only. See the research document for exact API/selection/repair semantics.
