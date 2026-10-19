# DMI-018 — Install, backup/restore and runtime baseline

- **Phase / priority:** 2 Self-host / P1
- **Status:** Planned
- **Depends on:** [DMI-017](DMI-017-self-host-dogfood.md)
- **Design:** [ADR-0002](../decisions/0002-durability-and-effects.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md)

## Deliver

Make the native CLI installable and updateable for a developer, document data locations and supported upgrade path, and provide SQLite backup/restore. Establish measurements and workload definitions before proposing numeric performance budgets. Distinguish measured concurrency/resource behavior from any dollar-budget claim; ADR-0005 defines no monetary cap. Document that native shell has no default deadline and output artifacts have no harness size cap, so external OS quotas remain the user's responsibility. Do not invent current performance claims.

## Acceptance

- Fresh install, upgrade and uninstall behavior preserve or explicitly remove user data only with user choice.
- Backup uses a SQLite-consistent mechanism; restore into a fresh location passes integrity/migration checks and recovers agents, conversation branches, transcripts, search, and paused task state without auto-running work. Ephemeral full shell-output artifacts are not promised to survive backup/restore.
- Record baseline methodology/results for startup, DB growth, event replay, TUI responsiveness during delegated work, configured worker concurrency, model switching, and ephemeral shell-output disk behavior; distinguish measured numbers from targets and do not present worker limits as a dollar cap.
- Failure/rollback path and DB lock/backup behavior are documented.

## How to test

Automate clean install/update/backup/restore smoke in CI where supported. Restore a populated temp DB and run integrity, search, branch/context, and paused-session recovery checks. Repeat benchmark workload with recorded environment; no threshold is implied until explicitly set. Confirm reports do not imply a default shell deadline, harness output-size cap, or monetary limits that are not implemented.
