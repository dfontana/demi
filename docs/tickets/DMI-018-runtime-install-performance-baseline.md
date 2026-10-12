# DMI-018 — Install, backup/restore and runtime baseline

- **Phase / priority:** 2 Self-host / P1
- **Status:** Planned
- **Depends on:** [DMI-017](DMI-017-self-host-dogfood.md)
- **Design:** [ADR-0002](../decisions/0002-durability-and-effects.md), [Architecture](../ARCHITECTURE.md)

## Deliver

Make the native CLI installable and updateable for a developer, document data locations and supported upgrade path, and provide SQLite backup/restore. Establish measurements and workload definitions before proposing numeric performance budgets. Do not invent current performance claims.

## Acceptance

- Fresh install, upgrade and uninstall behavior preserve or explicitly remove user data only with user choice.
- Backup uses a SQLite-consistent mechanism; restore into a fresh location passes integrity/migration checks and recovers agents/transcripts/search.
- Record baseline methodology/results for startup, DB growth, event replay, UI responsiveness under slow provider and bounded child concurrency; distinguish measured numbers from targets.
- Failure/rollback path and DB lock/backup behavior are documented.

## How to test

Automate clean install/update/backup/restore smoke in CI where supported. Restore a populated temp DB and run integrity, search and runtime recovery checks. Repeat benchmark workload with recorded environment; no threshold is implied until explicitly set.
