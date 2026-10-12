# DMI-012 — Searchable contexts and safe compaction

- **Phase / priority:** 1 MVP / P0
- **Status:** Planned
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
