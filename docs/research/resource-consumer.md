# Explicit owner resource consumer (DMI-013 → DMI-015 isolated increment)

**Shipped legacy consumer, not target UX.** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md) replaces the COMMAND_ID/AGENT_ID/JSON-file `resources` workflow with automatic text-only user/project discovery, lazy skill instructions/explicit selection and prompt expansion into user input, without a project trust prompt. Preserve provenance and untrusted-context distinctions; this authorizes no executable extensions, package installation, guest imports or MCP. The exact CLI/API and bounded evidence below remain valid until replacement; they do not require future consumers to remain explicit-only. Rebaselined DMI-015 follows redesign implementation/offline fixtures, not resuming the historical missing-key manual gate or fresh live/credential access.

This document records the bounded CLI consumer of the existing `demi-resources`
native API, independently accepted within its Linux/offline owner-input scope.
It is not acceptance of DMI-015 or a claim that the MVP workflow is complete.
The consumer is now present in the same automatically merged, parent-validated
root baseline as the separately accepted Process library implementation; that
merge received no new combined review and does not wire resources into the
DMI-010 Process product path. See the [integration status section](#combined-parent-integration-baseline).
The native resource API contract remains in [DMI-013](native-resources.md); the
submission uses the trusted-local [Client API](client-api.md).

## Explicit configuration and discovery

No source is inferred from the home directory, current directory, `.pi`,
repository state, or another ambient location. The owner names one absolute JSON
configuration file for every command. The file is trusted filesystem input and
must be an absolute, non-symlink regular file (32 KiB maximum), with strict known
fields and no duplicate object keys. It contains at most 32 source definitions:

```json
{
  "include_untrusted_sources": false,
  "sources": [
    {
      "id": "owner-skills",
      "kind": "skill",
      "scope": "global",
      "trust": "trusted",
      "root": "/absolute/owner/configured/skills",
      "enabled": true
    },
    {
      "id": "project-prompts",
      "kind": "prompt_template",
      "scope": "project",
      "trust": "untrusted",
      "root": "/absolute/owner/configured/prompts",
      "enabled": false
    }
  ]
}
```

`kind` is `skill` or `prompt_template`; `scope` is `global` or `project`;
`trust` is the caller's `trusted` / `untrusted` label. All source fields are
required. `include_untrusted_sources` defaults to false. Enabling that policy
only includes configured untrusted sources in discovery; every selected item
remains marked untrusted. Disabled sources are not opened by the resource API.
The existing `ResourceCatalog` validates IDs and absolute roots and owns
precedence, protected-path policy, bounded YAML parsing, and diagnostics.

```sh
demi resources list --sources /absolute/owner/resource-sources.json
```

`list` emits one bounded escaped JSON document containing catalog generation,
name, description, kind, provenance, the untrusted marker, and content-free
diagnostics. It does not select/return/store instructions or template bodies,
scan companion references, or expose absolute source roots. The existing API
reads only its bounded metadata prefix during discovery (which may include a
short body prefix); it does not parse or retain resource instructions. Catalog
limits remain 512 directory entries per root, 256 metadata files, and an 8 KiB
metadata prefix; CLI JSON output is capped at 512 KiB.

## Explicit selection and owner input

Select exactly one resource for one existing agent. Skills need no extra data;
prompt variables are read from a separate absolute bounded JSON file, never from
raw variable arguments:

```sh
# Skill selection

demi --db /absolute/state.sqlite resources apply COMMAND_ID AGENT_ID \
  --sources /absolute/owner/resource-sources.json \
  --skill review --confirm

# Prompt-template selection; every variable is a JSON string value

demi --db /absolute/state.sqlite resources apply COMMAND_ID AGENT_ID \
  --sources /absolute/owner/resource-sources.json \
  --prompt inspect --variables /absolute/owner/variables.json --confirm
```

`--confirm` is an explicit owner action, not proof of authenticated identity or
physical presence. Close the TUI first because Store ownership is exclusive.
The CLI invokes only `ResourceCatalog::select_skill` or
`select_prompt_template().render()` for the requested name; it never reads
references or injects another resource. Template interpolation is the existing
literal-once identifier renderer. The variables file must be a regular absolute
file, at most 256 KiB, with a JSON object of unique identifier keys and string
values only; it allows at most 32 variables and each value is bounded by the
existing 64 KiB renderer limit.

The selected `UntrustedContent` is serialized as compact deterministic JSON in
one ordinary owner `ClientCommand::Send` user message:

```json
{"schema_version":1,"content":{"text":"...","provenance":{"source_id":"owner-skills","kind":"skill","scope":"global","source_trust":"trusted","relative_path":"review/SKILL.md","resource_name":"review","snapshot_generation":1},"untrusted":true}}
```

The actual message, including JSON punctuation and escaping, must fit the
existing 12 KiB ordinary-message cap. If the selected skill or rendered prompt
is larger, the whole operation fails; it is never truncated and references are
never auto-loaded to compensate. This bound is intentionally smaller than the
native resource read/render bounds.

`Client` applies the stable command ID and exact-content idempotency contract on
the SQLite worker. An identical repeat returns the original acceptance without
another message; changing the selected item, provenance, or bytes under the same
key conflicts. After a committed submission with failed output, inspect the
transcript before deciding what to do; the CLI does not replay. The output is a
fixed status summary, never selected resource text.

A successful send is ordinary owner input and may make an idle agent Ready or
satisfy its existing waiting-input flow. The command does not construct a
provider/runtime, recover or schedule turns, approve/dispatch effects, change
grants, or authorize tools. Any later provider scheduling is a separate normal
owner action (for example, explicitly starting the TUI). The selection is not
persisted as a reusable setting or automatically inherited by children.

## Boundaries and limitations

- `SourceTrust::Trusted` is only caller-declared provenance. All text,
  descriptions, and rendered prompts remain untrusted user data, not system or
  assistant instructions, even when the source is owner-configured.
- Submitted bytes are ordinary local conversation content and may be present in
  SQLite and the existing FTS projection and may reach a separately started
  provider. This consumer adds no encryption, secret detection, redaction, or
  provider consent mechanism; do not put secrets in resource files or variables.
- Metadata and apply errors use fixed/sanitized CLI diagnostics. JSON string
  escaping bounds terminal control injection in discovery output. No absolute
  private source root, raw parser detail, selected body, or cause chain is
  intentionally emitted.
- This uses a trusted native Client in one local process, not authenticated RPC
  or a multi-user ACL. Existing resource confinement/protected-path rules apply;
  this command does not add filesystem capabilities or effect authority.
- `demi-resources` filesystem access remains Linux-validated and fails closed on
  unsupported macOS capabilities. No Windows implementation or parity claim is
  added.

## Isolated review and validation evidence

`crates/demi-cli/tests/resources.rs` uses temporary source roots and databases,
cleared subprocess environments, and the actual Client snapshot plus
`demi_core::provider::project` path. Linux-gated success fixtures cover
metadata-only discovery, enabled/trust policy, selected-only provenance and
untrusted User projection, literal prompt variables, exact 12 KiB / one-byte
over behavior, Client idempotency across subprocess reopen, unchanged grants/no
invocation scheduling, and committed output failure. Parser/config and database
error cases remain portable. Source-boundary fixtures serialize through Serde
and assert JSON parsing first: 32 distinct disabled sources load successfully
without opening roots, 33 distinct IDs fail the count bound, and exactly two
matching IDs fail duplicate validation. Before that correction, the old raw-JSON
fixture failed parsing on its unescaped ESC control byte (at char 130), while
the repeated-ID 33-entry case reached the count limit before duplicate-ID
validation. A macOS-only apply fixture asserts the fixed fail-closed error and
an unchanged transcript; Linux success cases are not compiled there. Fresh
independent Sol review of the complete source and documentation returned exact
**CLEAN in round 2**, after one test-only fix round. That round corrected the
source-boundary fixtures to use valid Serde-generated JSON, assert 32 sources
succeed without opening roots, use 33 distinct IDs for the count limit, and use
exactly two matching IDs for duplicate rejection; Linux-only success coverage
remains cfg-gated and the macOS fail-closed fixture remains conditional. No
production-code review fixes were needed.

Parent-observed Linux validation passed the 12-test focused suite and 20
default-parallel repetitions (**240 checks**), Rust 1.96.1 formatting, strict
workspace Clippy, **437 locked workspace tests**, locked workspace build, and
Unix PTY smoke. Parent also passed **189 Rust 1.89.0 `demi-core` tests**. The
workspace test used two build jobs with dev/test debug info and incremental
compilation disabled to limit disk pressure; these compilation-profile settings
affect debug symbols/build artifacts, not runtime behavior. No live provider
call was made: `provider::project` is tested directly. The macOS fixture was
not executed: the host is Linux and only `x86_64-unknown-linux-gnu` is
installed; no target was installed or network used. No credentials, external
network, actual user resource roots, or user database were used.

This consumer is accepted only within the bounded Linux/offline owner-input
scope. It does not integrate with the Process/P0 product path. At this isolated checkpoint, the remaining
DMI-015 automated workflow and manual-provider gate were pending; the legacy offline gate later passed, while ADR-0005 now holds/rebaselines the manual gate. No full MVP acceptance is implied. The subsequent combined-parent
validation and its no-new-merged-review limitation are recorded below.

## Combined-parent integration baseline

**Scope:** documentation handoff for an automatically merged, parent-validated tree. This is not a new review of the merged tree, a Process product integration, or DMI-015/MVP acceptance.

Accepted parent baseline `mzlrtzty` (`d6608e92`; earlier `e58ba810` records the initial merge revision) has independently accepted parents: Process library implementation `qpylmzxk` (`9cecb860`), accepted for trusted Linux library use only, and explicit resource consumer `okryokkl` (`147807e1`), accepted for bounded Linux/offline owner input. The merge was automatic, without conflicts or hand-written integration changes. This documentation handoff changes no implementation source or Cargo manifest/lockfile; no history-rewriting operation was performed.

The current CLI has two explicit commands: `demi resources list --sources ABSOLUTE_JSON` emits bounded metadata/provenance/diagnostics only; `demi --db PATH resources apply COMMAND_ID AGENT_ID --sources ABSOLUTE_JSON (--skill NAME | --prompt NAME --variables ABSOLUTE_JSON) --confirm` sends exactly one selection through the local Client as ordinary User input. There is no home/CWD/repository/`.pi` discovery. Apply carries provenance and `untrusted: true` in compact JSON, and fails without truncation if the complete message exceeds 12 KiB. It reads no references automatically, changes no grant, performs no recovery or turn scheduling, and creates no provider/runtime or effect authority. The native `demi-resources` API still has no automatic provider consumer. Submitted content is durable/searchable and may reach a provider only after a separate later provider start. `SourceTrust::Trusted` is caller-declared, not authenticated identity or proof the content is safe.

The parent runs on the combined root passed Rust 1.96.1 fmt, strict locked workspace Clippy, **491 workspace tests passed / 10 ignored**, locked build, Unix PTY smoke, and Rust 1.89.0 `demi-core` **228 tests**. Logs: `/tmp/demi-process-consumer-baseline-{fmt,clippy,workspace,build,pty,msrv}.log`. This is combined-parent validation only; there is no independent review verdict for the merged tree.

The source parents retain separate evidence, not additive merged-review claims:

| Parent | Review and parent-observed evidence |
|---|---|
| Process library (`qpylmzxk`) | Sol xhigh exact CLEAN in round 3 after two fix rounds; 479 workspace tests passed / 10 ignored and 228 core tests. Corrected repetitions: 100 nonempty suite runs / 1,380 checks (39 core Process, 11 core Write dispatch, 15 native Process, 3 native Write subprocess, 1 offline Cargo fixture ×20); accidental empty filename-filter runs are excluded. See [Process handoff](process-implementation.md#accepted-process-library-implementation-2026-10-18). |
| Resource consumer (`okryokkl`) | Sol exact CLEAN in round 2 after one test-only fix round; 437 workspace / 189 core tests, and the 12-test focused CLI suite ×20 = 240 checks. See the [isolated validation evidence](#isolated-review-and-validation-evidence). |

No live provider, credentials, external network, user resource roots/database, macOS execution, or standalone spike execution was used. The macOS-conditional resource failure fixture was not run. No performance claim is made.

At this accepted integration baseline, DMI-010 Process had no product CLI/TUI flags, independent grant command, owner review recording the three acknowledgments, or product dispatch. The later Linux product path is now accepted within DMI-010's bounded Linux contract; fresh independent review returned CLEAN and parent validation passed. See [process-product.md](process-product.md) and [current acceptance/evidence](../../STATUS.md#process-product-and-offline-mvp-acceptance). The offline DMI-015 workflow gate is accepted within its automated scope; its former configured-provider manual gate is historical and held under ADR-0005, with redesign implementation/offline fixtures next. This resource consumer is one bounded DMI-015 contribution, not the complete read/delegate/edit/process workflow or MVP acceptance.
