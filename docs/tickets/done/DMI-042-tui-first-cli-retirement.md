# DMI-042 — TUI-first launch and legacy CLI retirement

- **Phase / priority:** 1 MVP redesign / P0
- **Status:** **Done (2026-10-22) within bounded scope.** The public CLI now launches the TUI via `demi [OPTIONS]`; legacy public subcommands and administration workflows are removed without a compatibility shim.
- **Depends on:** [DMI-031](DMI-031-native-tool-trust-policy.md), [DMI-032](DMI-032-emissary-delegation-and-advisors.md), [DMI-033](DMI-033-model-pool-and-session-defaults.md), [DMI-034](DMI-034-jj-workspace-coordination.md), [DMI-035](DMI-035-native-file-tools.md), [DMI-036](DMI-036-unix-shell-and-output-artifacts.md), [DMI-037](DMI-037-conversation-tree.md), [DMI-038](DMI-038-automatic-context-compaction.md), [DMI-039](DMI-039-interruption-recovery-ui.md), [DMI-040](DMI-040-lazy-skills-and-prompts.md), [DMI-041](DMI-041-slash-command-discovery.md)
- **Design:** [ADR-0005](../../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../../decisions/0002-durability-and-effects.md), [Architecture](../../ARCHITECTURE.md), [Security](../../SECURITY.md)

## Delivered public surface

The only current CLI surface is `demi [OPTIONS]`; it launches the conversation TUI. There is no required subcommand and no hidden headless/admin mode. The default provider is the deterministic, zero-network scripted fixture. Public flags are:

- `--db` (default `.demi/context.sqlite`)
- `--provider {scripted,openai}` and optional `--model`
- `--model-config`
- `--session-default-model`, `--session-cheap-model`, `--model-preset {default,cheap}`
- `--thinking` and `--minimum-context-window`
- `--max-workers` and `--max-fanout`
- `--help` and `--version`

External provider selection is an explicit network/cost choice. Startup errors do not print credentials or provider response bodies. Current help is preserved in the [STATUS handoff](../../../STATUS.md#current-acceptance-and-validation) and `/tmp/demi-simplification-validation/help.txt`.

The public binary no longer accepts the former `tui`, `demo`, inspection/search/context/resource, workspace registration/grant/check, review/dispatch, call-closure, or raw effect/recovery/reconciliation commands and aliases. Legacy CLI-only source modules and their tests were removed rather than preserved behind private compatibility routes. Lower-level Store/runtime/effect APIs and durable internal machinery remain where needed for same-version correctness; their presence is not a public CLI promise. `docs/LEGACY-CLI.md` is a historical, non-runnable archive, not current user instructions.

The actual default TUI and PTY smoke cover paused startup, explicit conversation continuation, branches/import, compaction, skills/prompts/picker, guided recovery, and terminal restoration. Private SQLite fixture setup in the PTY script is test-only, not an administrative interface. `launch.rs` covers current help/options, removed-command rejection without state creation, fixed bounded errors, and unsupported-format preservation.

## Acceptance

- `demi [OPTIONS]` launches the default TUI; no new headless runner, flat database API, `tui`/`demo` subcommand, or hidden admin command exists.
- Essential DB/provider/model/session settings remain available as launch flags. External-provider selection is explicit; the default scripted path is deterministic and zero-network.
- Former public admin workflows do not appear in help or function as compatibility entry points. Internal durability/search/effect machinery remains only as implementation requires.
- Unsupported old state is preserved and rejected with bounded guidance; there is no migration/conversion gate, automatic deletion, or adoption of old grants/approvals. Same-version reopen remains paused and preserves evidence without blind replay.
- Retired CLI fixture removal is not counted as the DMI-015 integrated workflow test or acceptance.

## Review and validation evidence

DMI-042 was included in the consolidated review of DMI-037/038/039/042. Its complete removal and launch behavior were reviewed together with same-version paused startup and deterministic PTY paths. Round-3's sole LOW finding concerned DMI-039 activity labeling after linked recovery, not CLI retirement; its narrow closure is recorded without reclassifying round 3 as CLEAN or claiming a fourth broad review. See [STATUS review history and validation](../../../STATUS.md#consolidated-dmi-037-042-acceptance-2026-10-22).

All six parent-observed final Linux checks passed. The workspace total fell from the earlier 702 to 620 passed / 11 ignored because legacy-CLI-only implementation/tests were retired, not because coverage failed; `demi-core` grew from 301 to 334 passed / 1 ignored. The cohesive DMI-015 gate remains unrun. No macOS parity, live provider, credentials, external network, real user database/workspace, old-schema conversion, or compatibility promise is claimed.

## Non-goals

No legacy CLI/API/database/config shim, schema migration/conversion gate, automatic deletion, headless service, general DB administration API, credential/live-provider test, automatic effect replay, or deletion of internal durability machinery required for same-version correctness.
