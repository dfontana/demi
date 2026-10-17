# DMI-012 — Searchable contexts and safe compaction

- **Phase / priority:** 1 MVP / P0
- **Status:** Implementation candidate — R1 CLI correction worker-validated; pending coordinator integration and independent re-review
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-003](DMI-003-foundation-validation.md)
- **Design:** [Architecture](../ARCHITECTURE.md), [ADR-0002](../decisions/0002-durability-and-effects.md)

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

## Implementation candidate evidence

See [context/compaction contract, CLI workflow, evidence and limitations](../research/context-compaction.md). This is not coordinator acceptance or an independent-review claim; the coordinator owns the corresponding shared roadmap/status updates.

- Schema **10** atomically migrates/backfills FTS from a filtered transcript view; source/summary mutation and deletion fail closed. Explicit search-only retention/restoration never purges originals or changes selected context.
- Literal Unicode phrase search has root/optional-agent scope, 512-byte query bounds, 1–100-entry keyset pages and an append watermark. Private approvals/closure evidence/events/mail duplicates/summaries are excluded.
- Explicit caller-authored summaries bind original source IDs/range/SHA-256/generation, format version 1, per-agent revision, provenance and optional model/token metadata. Original messages are immutable; no provider is automatically invoked.
- Provider context protocol **v2** includes explicitly selected Summary entries as untrusted non-verbatim data. The actual runtime uses the fenced Store projection and the OpenAI adapter preserves that distinction on loopback wire. Active original tool pairs and deferred mail remain ordered; stale source/generation or insufficient exact suffix capacity fails closed rather than retrieving FTS hits/truncating selected summaries.
- Offline `context source/compact/selected/state/select/retain-search/rebuild-search` and paginated `search` CLI operations are available without provider/recovery/scheduling.
- Initial candidate validation before review R1: Rust 1.96.1 fmt, strict workspace Clippy, **380 locked workspace tests**, build; Rust 1.89.0 **177 core tests**; **20 focused repetitions / 360 checks**. Eighteen tests added: 15 core, 2 CLI subprocess, 1 loopback wire. One full-run legacy-search compatibility regression was corrected and documented.
- R1 fixer independently reproduced private parser/DB-open/search errors and environment-enabled backtraces with **five failing subprocess regressions**. Context and paged search now share command-aware fixed parser/DB errors and Display-only final reporting; search operation/output errors are also fixed. Coverage includes invalid UTF-8, malformed prefixes/confirmation, private corrupt/owned DBs, roughly 40 KB argv, and failed stdout after a committed summary without resubmission. Final fixer-observed validation: Rust 1.96.1 fmt/strict workspace Clippy/**385 locked tests**/build; Rust 1.89.0 **177 core tests**; **20 repeated focused/accepted-Write suites / 1,020 checks**, all passing after correction. See [R1 measurements, scope and logs](../research/context-compaction.md#review-round-1--r1-cli-error-boundary-correction-worker-evidence). This is fixer evidence, not acceptance or a re-review verdict. No live provider/real credentials/external network/user workspace; no macOS/spike execution. Next coordinator action: independently re-review R1, run combined integration/PTY, and reconcile shared documentation.

**Bounded limits:** one selected original-prefix summary per agent, 256 source entries / 1 MiB canonical JSON, 8 KiB summary within a 12 KiB labeled envelope; exact remaining suffix must fit the existing 16-entry / 64 KiB context and native-pair constraints. No automatic summarizer, multi-chunk/nested compaction, source purge, arbitrary branch editor, UI action or authenticated RPC surface. Search retention is not privacy erasure. See the research document for exact API/selection/repair semantics and next integration action.
