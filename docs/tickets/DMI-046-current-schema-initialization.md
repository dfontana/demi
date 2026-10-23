# DMI-046 — Initialize the current SQLite schema directly

- **Phase / priority:** Phase 1 storage cleanup / P1
- **Status:** Planned — source-inspected ticket only; implementation is not authorized by creating it.
- **Depends on:** [DMI-045](DMI-045-retire-legacy-read-and-control.md) (transitively [DMI-044](DMI-044-retire-legacy-effect-execution.md) and DMI-043)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md)

## Goal and boundary

After DMI-044/045 settle the retained storage, replace the historical numbered version-1-through-10 schema construction used for an empty database with one atomic creation of the accepted current schema. This removes an obsolete *new-database construction sequence*, not migration support: initialization already accepts only an actually empty `user_version=0` database or the exact current format, and older/nonempty state is rejected without conversion or deletion. On the inspected pre-cleanup source the current version is 11; use the version chosen by accepted DMI-045, not a presumed value.

This is a planned bounded Store-initialization change, not authorization to implement it, change the product schema independently, or weaken same-format restart behavior.

## Exact source targets and treatment

| Source | Change / keep boundary |
|---|---|
| `crates/demi-core/src/store.rs::init` (around line 524): `version`/`empty` preflight, pragmas, transaction, `if version == 0`, `if version < 2..10`, `ALTER TABLE`, numbered `PRAGMA user_version`, and post-transaction initializers | Keep preflight before journal/mutation, foreign-key/WAL/synchronous setup, worker-thread execution, and one transaction for all persistent current-schema DDL plus its version stamp. Replace only the historical sequence with direct current-schema creation for empty state. Keep per-connection initialization calls. |
| `crates/demi-core/src/store/context.rs::migrate` | Replace migration-only drops/version-10 path with current-schema DDL for new stores. Preserve the filtered `searchable_messages` FTS5 external-content schema, insertion predicate, immutable-message/summary triggers, index correctness, and `Store::rebuild_search`; no FTS rebuild/drop on current-format reopen. |
| `crates/demi-core/src/store/conversation.rs::init` | Keep durable branch tables and origin/membership/immutability triggers in the fresh current schema; do not delete their live definitions because they use `IF NOT EXISTS`. Keep `TEMP activation_live` and `TEMP conversation_worker_holds` creation on each Store connection. |
| `crates/demi-core/src/store/compaction.rs::init` | Keep both per-connection TEMP maintenance tables; these are not persistent migrations or obsolete schema. |
| `crates/demi-core/src/store/tasks.rs::init` | Keep current task storage checks (`old_tasks`, `SELECT origin`) and all per-connection TEMP capacity/model tables. Put retained durable task tables in the fresh current schema; do not erase current task-layout rejection or TEMP setup with the numbered-sequence cleanup. |
| `crates/demi-core/src/store/managed_workspace.rs::init` | Put retained durable managed-jj tables in the fresh current schema, but preserve every-open recovery that changes abandoned operation intents/workspace state to Unknown without jj work or replay. |
| `crates/demi-core/src/store.rs` `TEMP effect_worker_holds` setup | Keep it on every connection. Treat all TEMP worker/admission/maintenance holds as ephemeral per-connection state, never as durable schema to migrate or remove. |

The one fresh-schema definition includes only storage retained after DMI-044/045. Do not restore retired approval/grant/registration/batch tables merely because they appeared in historical version blocks. Keep the existing small SQLite initialization path; no schema generator, compatibility layer, data converter, or new architectural framework.

## Storage and failure contract

- Accept only an empty version-0 database or an intact database at the exact accepted current version. Validate before changing journal mode or persistent objects. Unsupported versions, nonempty version-0 files, and malformed/incomplete current layouts fail closed; preserve bytes, schema, data, `user_version`, and journal mode. Never repair an unsupported layout by `CREATE IF NOT EXISTS` or drop/convert it.
- For empty state, create every retained persistent table, index, view, FTS object, and trigger and set the current version in one transaction. A failure leaves no partial current schema or version stamp. Keep SQLite work on its existing worker connection.
- Same-format reopen performs no persistent schema conversion, drop/rebuild, or version bump. Retain records, FTS behavior, task/model/cwd pins, managed-workspace uncertainty, and paused recovery semantics. Connection-local TEMP tables are initialized anew on each connection; this is not persistence or replay.
- FTS indexes only the existing searchable transcript projection; private events/mail and excluded roles remain unsearchable. Preserve trigger filtering and explicit index-rebuild behavior.

## Deterministic acceptance

Use disposable file and in-memory stores only; no user database, credentials, provider, or network. Extend the existing storage/FTS tests rather than retaining historical migration fixtures as acceptance:

- `crates/demi-core/tests/storage_format.rs::empty_file_and_memory_initialize_and_current_format_reopens` proves both empty-file and memory creation, same-format reopen, and the post-DMI-045 version. Preserve `nonempty_unversioned_databases_are_rejected_without_initialization_or_journal_changes` and update unsupported-version coverage for the accepted version.
- `crates/demi-core/tests/migration_ledger.rs::unsupported_versions_preserve_original_database_contents` proves unsupported data/version preservation; extend/assert schema and journal-mode preservation as appropriate. Keep task-layout coverage in `unsupported_old_task_storage_is_rejected_without_reconstructing_or_deleting_it` (`src/store/tasks/tests.rs`).
- `crates/demi-core/tests/context.rs::same_version_reopen_indexes_only_transcripts_and_rebuild_repairs_index_loss` verifies the filtered FTS contract and explicit rebuild. Replace migration-only expectations in `malformed_context_migration_rolls_back_schema_version_and_old_index` with nonmutating unsupported-format rejection; do not keep a v9→current upgrade path.
- Preserve `crates/demi-core/tests/ledger.rs::real_same_version_reopen_fts_and_unknown_recovery`, `crates/demi-core/tests/native_policy.rs::same_version_reopen_preserves_intent_unknown_and_known_outcomes_without_execution_or_legacy_conversion`, and `crates/demi-core/src/store/managed_workspace/tests.rs::abandoned_intent_reopens_unknown_with_observations_and_no_automatic_work`.
- Verify every required TEMP table exists on a newly initialized file/in-memory connection and after same-format reopen, while the durable schema/version is unchanged. Demonstrate transaction rollback on a controlled fresh-schema DDL failure without adding a general-purpose schema framework.

Acceptance records the post-DMI-045 schema version, source/table inventory removed versus retained, test evidence, and any host limitation. No migration or conversion test is required or permitted.

Run and record all six project checks on an authorized implementation; these are planned commands, not evidence for this ticket:

```sh
cargo +1.96.1 fmt --all -- --check
cargo +1.96.1 clippy --workspace --all-targets --locked -- -D warnings
cargo +1.96.1 test --workspace --locked
cargo +1.96.1 build --workspace --locked
python3 scripts/smoke_tui.py
cargo +1.89.0 test -p demi-core --locked
```

## Non-goals and next action

No old-schema migration/backfill, v1–10 compatibility, schema conversion, automatic deletion/reset, format redesign outside DMI-044/045, provider/runtime changes, manual recovery rituals, Windows support, or macOS parity claim. After DMI-045 is accepted, separately authorize implementation against its exact retained schema and version; this Planned ticket itself changes no runtime or storage behavior.
