**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence.

# DMI-003 — Foundation contract and recovery validation

- **Phase / priority:** 0 Foundation / P0
- **Status:** Done — workspace/MSRV, CLI, locking, migration, search, and PTY crash/restart checks; see [evidence](../../../STATUS.md)
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md)
- **Design:** [bootstrap contract](../../BOOTSTRAP-CONTRACT.md), [Architecture](../../ARCHITECTURE.md)

## Deliver

Close the scripted slice's verification gaps without claiming the system is production-ready. Test its exact API/CLI scenarios, SQLite migration and searchable transcript behavior, and reconcile documentation to what actually exists.

## Acceptance

- Fresh and existing DB open/migration tests pass; interrupted runtime recovery and second-process file lock behavior match the contract.
- Search remains scoped to the requested root, handles empty/Unicode queries safely, and returns only persisted searchable text.
- CLI demo/agents/transcript/search and TUI behavior match the contract or the contract is updated in the same change.
- Foundation docs make no claims of real provider, coding tools, Wasm components, exactly-once effects or completed features.

## How to test

Run `cargo test --workspace` and exercise the documented demo plus close/reopen and search flow on a temp DB. Record commands/results in the implementation handoff; do not mark Phase 0 complete without observed results.
