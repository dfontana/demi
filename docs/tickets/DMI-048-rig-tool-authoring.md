# DMI-048 — Native-file schema/tool authoring reuse gate

- **Phase / priority:** Phase 1 bounded dependency reuse / P2
- **Status:** Planned — a bounded replacement gate, not an implemented Rig tool integration
- **Depends on:** [DMI-043](DMI-043-codex-subscription-authentication.md), [DMI-045](DMI-045-retire-legacy-read-and-control.md) (retire legacy read/control/startup paths before evaluating the remaining ordinary-native authoring)
- **Design:** [ADR-0004](../decisions/0004-dependency-reuse-and-rig-gate.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [DMI-035](done/DMI-035-native-file-tools.md), [Architecture](../ARCHITECTURE.md)

## Deliver and stop rule

Evaluate one native tool family: `read_file`, `list_files`, `search_text`, `write_file`, and `edit_file`. Determine whether pinned Rig 0.44.0 authoring/schema APIs can replace their duplicated definition/argument-authoring code with a smaller implementation **without** changing execution authority, strict argument validation, durable tool semantics or filesystem behavior. Start with `read_file`; extend only within these five tools if that proof shows real deletion. Do not roll out a new tool framework first.

A documented **NO-GO** with an executable minimal counterexample/cost comparison is a complete, valid bounded outcome. If the fit is only extra trait wrappers, another registry, weaker parsing, or callbacks outside Demi's ledger, retain the current authoring path and stop. A schema-only improvement must be labeled schema reuse, not an implemented replacement of tool execution. No mandatory speculative follow-up or wider rollout follows from either verdict.

This planning ticket authorizes no implementation, dependency change or experiment execution now. Production replacement, if justified by a later authorized gate, is confined to this family and removes its replaced path in the same change.

## Inspected API facts

`rig-core` 0.44.0 already contains the relevant contracts; `rig-agent` is **not** necessary to author a tool:

- `src/tool/contextual.rs`: `Tool` has typed `Args: Deserialize`, `description()`, `parameters() -> serde_json::Value`, `call(&mut ToolContext, Args)`, and `map_error()`. `tool_definition(&T)` copies that metadata into a Rig completion definition. It does **not** derive the argument schema or enforce its numeric/string constraints.
- `src/tool/portable.rs`: `PortableTool` receives owned arguments without runtime authority. Its blanket `Tool` implementation does not supply a durable Demi dispatch or publication check. Native filesystem work cannot be converted into an ambient context-free callback merely to fit it.
- `ErasedTool::execute` deserializes arguments, invokes `Tool::call`, and converts output/errors. Its private `parse_tool_args` retries the JSON literal `null` as `{}` after a typed parse failure. Rig's `DynamicTool` callback receives `Value`, which cannot preserve duplicate JSON-key evidence. Neither path is a substitute for Demi's strict raw-input checks.
- `rig_core::schemars` is re-exported; `schemars::JsonSchema`/`schema_for!` are candidates for schema generation from the same argument types. Schema generation is not runtime validation. Rig's optional `rig_tool` macro is behind the disabled `derive` feature; the macro implementation was not present in the inspected local sources, so no claim is made that it preserves Demi's raw validation, schemas or host checks. Inspect and compile-test it before proposing it; it is not a required dependency of this gate.
- `rig-agent` 0.44.0's `src/tool/mod.rs` re-exports the core traits and adds `ToolSet`, `ToolCatalog`, execution and server machinery. Those registries/servers are not needed here and are not an adoption target.

## Exact source targets and shared host contract

| Demi target | Candidate replacement / invariant |
|---|---|
| `crates/demi-workspace/src/native_files.rs`: `tool_definitions` and `ReadArguments`, `ListArguments`, `SearchArguments`, `WriteArguments`, `EditArguments` | Prove whether generated argument schemas plus Rig `Tool`/`tool_definition` actually remove the five hand-maintained JSON schemas/metadata duplications. Compare a direct schemars-only implementation as the smaller alternative; adding Rig solely for its schemars re-export is not a Rig tool-authoring win. |
| Same file: `Request`, `parse_request`, `parse`, `valid_path_text` | Keep typed raw parsing and semantic validation unless a proven equivalent replacement removes them. Rig `Deserialize` alone does not replace byte bounds, NUL/control checks, range checks, paired search cursors, encoding validation or duplicate/unknown-field rejection. No trait-only wrapper around an unchanged second parser/schema table. |
| Same file: `NativeFileHost::execute`, `FileGate`, `JoinedFileWorker`, `execute_request`, filesystem operation functions | Execution remains receipt-bound through the existing `NativeTaskHost`; retain exact dispatch cwd, joined blocking I/O, `Store::native_tool_live` publication checks, cooperative stop, observation mapping and safe-save/stale-edit behavior. If a Rig `Tool::call` is used, it is reachable only inside this admitted host invocation with borrowed host-owned dispatch context, never from arbitrary model JSON. No dummy `call` implementation merely to extract metadata. |
| `crates/demi-workspace/src/native_tools.rs`: `OrdinaryNativeHost::tools`/`execute` | Keep one definition/dispatch source for the existing ordinary-native host. Do not register the same tools in a Rig `ToolSet`/server and the host policy, or maintain a parallel name-to-callback map. Shell and managed-jj routes remain unchanged. |
| `crates/demi-core/src/native_policy.rs`; `crates/demi-core/src/store/native_policy.rs`: policy validation, commit, `start_native_tool`, `native_tool_live`, joined finish | Preservation/test targets, **not** Rig adoption targets. Keep `NativeTool`/`ToolDefinition`/`NativeToolDispatch` host-neutral and opaque authority host-derived. Core owns role/access checks, intent, single-winner start, task/run/generation/branch fences, reserved argument denial, result pairing and durable completion. Keep Rig and schemars out of `demi-core`. |

Evaluate the ordinary-native path remaining after DMI-045; do not wrap or resurrect its retired grant-bound read/control/startup routes. DMI-045 is cleanup, not an assumed new runtime framework. Rig metadata carries no authorization. `Inspect` remains the three reads; `Work` remains both mutations. Emissary role denial and full-tool advisor behavior must not change. No ToolContext key, call ID, name, model-provided cwd/role or serialized receipt can mint Demi authority.

## Strict validation and behavior to preserve

- Definitions remain bounded object schemas with `additionalProperties:false`, exact required fields and optional defaults. Core currently permits at most 4 KiB per schema and 2 KiB per description; schema references/definitions/dialect expansion must fit the provider's supported subset rather than be silently stripped. Snapshot/semantic comparison must expose all intentional differences.
- Preserve typed `deny_unknown_fields` and rejection of duplicate typed fields, malformed/non-object JSON, invalid types and numeric overflow. Keep the adapter's 7 KiB argument limit and core's 8 KiB proposal cap; JSON Schema `maxLength` is not a replacement for Rust UTF-8 **byte** limits.
- Retain path limits and control-character rules; do not regress valid generated list/search cursors containing escaped control characters. Preserve read offsets/page bounds, search query/depth/hits/files bounds and paired cursor fields, exact encoding choices, and existing defaults. Do not normalize hostile input into an accepted request through `Value` or null-to-empty coercion.
- Retain permission/error behavior, nonregular/FIFO handling, binary base64 behavior, nested create-only saves and unique-snippet/full-snapshot stale-edit checks. Do not relabel ordinary read/verify/rename as filesystem CAS, confinement or rollback.
- Return the same bounded `NativeToolResult` and native untrusted envelope through the existing durable completion path. Rig's output conversion/error classification must not leak raw sources, invent success, change unknown host failures into known denial, or become a second authoritative tool result.
- No external I/O on malformed/denied arguments; no SQLite transaction across schema preparation, tool or filesystem waits. Cancellation/future drop must join all I/O and cleanup before releasing capacity/Store ownership; do not adopt a callback that spawns detached work.

## Bounded experiment, incremental costs and verdict

1. Freeze the five existing schemas, argument acceptance/rejection fixtures and public tool-result behavior. Prototype `read_file` against `rig_core::tool::Tool`/`tool_definition` and generated-schema alternatives in an isolated adapter test/harness. A rejected prototype need not enter production.
2. Show exactly which current schema/metadata/parser code each candidate deletes, and which strict checks remain necessary. If a Rig trait merely delegates to unchanged code, compare that honestly with doing nothing and with direct schemars reuse. Do not count renamed/moved code or deleted safety checks as simplification.
3. Only a promising first proof may cover the other four tools, still within this ticket. A GO requires one production authoring path for all adopted definitions, no second registry, and removal of the superseded path. A partial schema-only result cannot claim all five typed dispatchers replaced.
4. Record production additions/deletions, retained validation, adapter glue and tests separately, plus schema sizes and dependency/feature changes. Count the cost of `ToolContext`/error/output conversion and schema normalization. Require **net production-code deletion or an equally concrete reduction in independent authoring sources**, not a claim that framework terminology is inherently simpler.
5. Current `demi-workspace` has no Rig dependency. Adding `rig-core = "=0.44.0"` with default features disabled adds a new crate-layer coupling even though the application already builds it. `schemars`/`schemars_derive` 1.2.2 are already in the workspace lock through Rig; making schemars direct is still an explicit dependency decision. Enabling Rig derive would add the currently absent `rig-derive` package/features. `rig-agent`, a tool bus/server, guest toolchains and catalog/memory machinery are unnecessary costs and disallowed in this gate.
6. Measure the actual incremental graph/features/build impact against the baseline, record license/MSRV/maintenance/security evidence for any new direct dependency, and keep application Rust 1.96/core Rust 1.89. Do not reuse the historical standalone Rig spike's total package count as an incremental number. A NO-GO leaves no unused production dependency/feature, parallel implementation or mandatory future rollout.

## Acceptance and deterministic validation

- Produce an explicit GO/NO-GO report with pinned API references, before/after authoring examples and the cost/deletion inventory. For NO-GO, include the minimal failing behavior or measured duplication/cost that decides it; retained native code remains the supported path. For GO, demonstrate replacement rather than an added facade.
- Differential tests cover valid defaults and every invalid-input class above, schema validation/size, duplicate names and role/tool classification. Test multibyte byte-limit boundaries, unknown/duplicate fields, literal `null`, arrays/scalars, reserved authority fields, invalid cursors, and no-I/O denial.
- Exercise the actual Runtime and native host, not just direct `Tool::call`: exact single call/result IDs and durable intent before work; no dispatch without the opaque receipt; emissary mutation denied; worker work allowed; late results fenced after cancellation/branch activation; joined cleanup retains capacity. Preserve Unknown on panic/failure and paused same-version reopen with zero effect replay.
- Extend `crates/demi-workspace/tests/native_files.rs` and in-file native-files tests, including `worker_invalid_arguments_are_rejected_before_filesystem_access`, control-character cursor round trips, stale/permission failures and `cancellation_after_file_effect_fences_the_result_and_joins_host_work`. Reuse core `tests/native_policy.rs` and conversation tests for shared invariants; no Rig-dependent test import in core.
- All fixtures use disposable local directories/databases and in-process/scripted providers. No credentials, external network, real user workspace/database or live provider; Linux/macOS only, with actual host coverage and fail-closed gaps disclosed.

On a later authorized gate run, record its focused harness command and all six project checks below. These commands have **not** been run as evidence for this planning ticket:

```sh
cargo +1.96.1 fmt --all -- --check
cargo +1.96.1 clippy --workspace --all-targets --locked -- -D warnings
cargo +1.96.1 test --workspace --locked
cargo +1.96.1 build --workspace --locked
python3 scripts/smoke_tui.py
cargo +1.89.0 test -p demi-core --locked
```

## Non-goals and next action

No shell/jj/resource/control-tool conversion, general tool SDK/registry, Rig runner, plugin/WIT/MCP boundary, automatic schema-based authorization, native sandbox, compatibility shim or migration. Do not change the durable ledger to suit an authoring API. After DMI-043 and DMI-045 are accepted and this gate is separately authorized, run the single `read_file` replacement comparison; stop at a justified NO-GO if it cannot simplify the existing path.
