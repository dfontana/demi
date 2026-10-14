# DMI-008 read tools — delivered library increment and handoff

**Status: In progress.** The bounded primitive, opt-in library runtime, interrupted-call closure and standalone owner workspace configuration are implemented. DMI-008 is not complete: CLI/TUI runtime filesystem enablement remains gated on `.gitignore` semantics and a practical bounded output workflow. Configuration commands alone never install a tool host. Explicit owner closure preserves effect ambiguity and never replays work.

## Delivered

### Confined read primitives

`demi-workspace::readonly::ReadOnly` implements `read_file`, `list_files` and literal, case-sensitive `search` on the handle-pinned `Workspace` from DMI-009. It is not an authorization boundary by itself; direct calls require a trusted caller. It returns typed data marked untrusted.

- Reads are capped at 64 KiB. Traversal caps depth at 8, directories at 64, entries per directory at 512 and returned files at 256. Search charges a conservative 64 KiB per attempted file against 4 MiB, caps hits at 64 and emits at most 200 characters per matching line.
- Exact configured secret tokens are redacted before output and search matching. Common sensitive assignment lines are replaced; private-key blocks and protected paths are denied. This is not general secret detection: transformed, encoded, unrelated or otherwise unrecognized secrets can remain.
- Hidden components, common build/dependency directories, credential/private-key names and local database files are protected. Host-configured ignored prefixes can only narrow access and are matched by path component. Current policy is **explicit prefixes plus protected built-ins only**; `.gitignore` files are not parsed.
- Filesystem access currently requires Linux `openat2` and verified procfs. macOS is in scope but fails closed pending a safe native backend; Windows and other host OSes are explicitly out of scope. Cancellation is cooperative between operations; it cannot stop an already-blocked filesystem syscall. This is not an atomic snapshot against concurrent workspace changes.

### Native host and durable runtime integration

`demi_core::native::NativeToolHost` is a host-neutral synchronous interface. `demi-workspace::host::NativeReadHost` maps a fixed set of opaque scope strings to immutable `ReadOnly` capabilities. Its strict operation schemas expose no root/scope/grant override. Legacy embedding code must keep the same scope bound to the same root and policy across restarts, or issue a fresh scope if either changes; the raw builder does not enforce this across hosts. The schema-7 registration workflow below supplies persisted identity checks without changing the trusted nature of these native APIs.

Schema 5 adds durable per-agent workspace grants with epochs and native call records. `Store::set_workspace_grant` is a trusted local-owner API, not authenticated ACL/configuration. Grants are not inherited. A scope string is an opaque host registration key, not a path.

`Runtime::start_with_tools` is the explicit library opt-in. With both a host and an agent grant, the runtime advertises and dispatches the three read operations. `Runtime::start` has no host; existing CLI/TUI entry points use that path and remain unchanged with **no filesystem exposure**. Standalone CLI commands now register explicit roots and grant/revoke scopes, but do not install a runtime host.

For a single accepted read call, the runtime commits proposal and durable intent before I/O; the host receives a stable `native:<run-id>` invocation ID, separate from the provider's `call.id`. The exact call ID is used for the paired tool result. A call with no grant, invalid schema, or stale grant is paired with a structured denial without filesystem dispatch. Successful output is untrusted. `Invocation.native_call` exposes call ID, `pending`/`output`/`error` status, allowlisted error code and optional owner closure evidence; file content is in the paired transcript/result, not the inspection metadata.

The grant/run fence is checked on the actual blocking worker after it has acquired a bounded permit and started executing, then checked again at result commit. This closes the queued-revocation gap: revocation while waiting for capacity prevents the host call. If revocation or cancellation occurs after an authorized filesystem syscall begins, the syscall cannot be preempted; the final fence prevents stale/revoked content from being published. A started but unobserved call is ambiguous and is never automatically replayed.

Native blocking permits are shared among clones and runtime generations of the same `Store`; a tools-enabled runtime fixes capacity on first use to `max_workers + 1`, and a later changed capacity is rejected. A permit remains held by the blocking closure even if its async supervisor is aborted, preventing a detached worker from escaping the configured bound.

Native calls accept one tool proposal per provider round and share the same finite per-task tool-round budget as control calls. Child notices and queued input are appended only after the assistant-call/tool-result pair so the provider context preserves ordering. `Invocation.native_call` is deliberately non-content metadata. Deterministic tests cover end-to-end pairing, denied/no-inheritance and explicit grants, scope forgery, revocation/capacity races, Store/runtime restart behavior, migration rollback, blocking-worker failure isolation, durable invocation-ID separation and notification ordering.

## Owner workspace configuration — schema 7

Close the TUI first; standalone commands use the same exclusive Store ownership. Use the same `--db PATH` for registration, agent inspection and grant changes:

```sh
demi --db PATH register-workspace /absolute/workspace --ignore private --confirm
demi --db PATH list-workspaces
demi --db PATH grant-workspace AGENT_ID SCOPE_FROM_REGISTRATION --confirm
demi --db PATH revoke-workspace AGENT_ID --confirm
```

Registration emits JSON with a newly generated opaque `ws-...` scope, explicit absolute UTF-8 root and non-secret versioned descriptor. List returns a JSON array of those records, not file content or grant assignments. Every registration is fresh, even for identical inputs; there is no update/rebind/delete API or automatic grant transfer. Policy changes require a new registration and deliberate per-agent grants. Grant/revoke advance the existing epoch and never schedule, retry or inherit to children. Repeated grants/revocations advance the epoch again rather than acting as command-ID-deduplicated receipts. Registration/grant failure does not replace a prior grant.

`demi_workspace::registration::{register,reconstruct,read_host,grant}` is the trusted adapter workflow. Filesystem work runs on a blocking worker outside SQLite. It pins the explicit root first and derives Linux `statx` identity from that exact handle: device, inode, mount ID and birth time, plus boot ID. Reconstruction opens the saved path, compares identity on the newly pinned handle, validates the complete policy descriptor and only then returns a `ReadOnly` capability or single-scope `NativeReadHost`. Missing/replaced/symlink roots, changed identity, unsupported policy and missing identity facilities fail closed. Whole-root-path `openat2(NO_SYMLINKS)` rejects symlinked ancestors and trailing slash/dot bypasses without a pathname precheck. **A reboot requires fresh registration and explicit regrant**; mount changes can also invalidate registrations. This conservative tuple mitigates inode reuse but is not cryptographic filesystem identity or protection against hostile same-user/kernel/DB manipulation. Once reconstructed, the capability remains bound to its pinned directory even if the pathname moves.

Policy v1 is protected built-ins plus saved explicit ignored prefixes; `.gitignore` is not parsed. Policy semantics must get a new version rather than silently changing the meaning of existing scopes. This workflow stores no secret tokens and does not offer a token-redaction configuration; existing common-assignment/private-key/path filtering remains, with no general secret-detection claim. Raw `ReadOnly` construction still supports trusted in-memory tokens separately.

The host-neutral Store persists bounded opaque descriptors in `workspace_registrations` (v6→v7 transactional migration). `register_workspace` always issues a fresh scope; `registered_workspace(s)` inspect records; `grant_registered_workspace` compares the verified descriptor and changes the grant in one transaction; `revoke_registered_workspace` shares the existing epoch update. The Store cannot independently prove a native caller reconstructed a capability. Legacy `set_workspace_grant` and raw host builders remain unchecked trusted APIs, not authenticated ACLs. A caller must explicitly use `read_host` and `Runtime::start_with_tools`; CLI/demo/TUI still use `Runtime::start` and expose no filesystem operations.

The registry list is currently unpaginated and registrations have no retirement UI; these are owner-local configuration limits, not permission to silently delete/reuse old scopes.

## Effective output limit and workflow gap

The read primitive and `NativeReadHost` each allow a serialized reply up to 16 KiB. The runtime applies a tighter ~4 KiB serialized tool-result envelope cap to leave room in the current 12 KiB provider projection for the call, JSON escaping and neighboring context. A larger otherwise-valid host output becomes a structured `limit` result rather than partial success. Thus the documented 16 KiB primitive limit is **not** the effective end-to-end budget.

Before implementing a coding workflow, choose a practical and testable policy: for example, smaller explicit read limits plus paging/ranged reads, a revised context allocation, or another bounded result protocol. Do not remove the cap without accounting for the total provider request budget and paired-call context.

## Explicit interrupted-call closure — never replay

Provider proposals and native invocation intent are durable before host work. Recovery classifies intent-only calls as `not_started` and started calls as `unknown`; cancellation similarly preserves started-call ambiguity. Neither path calls the host again. A missing native result blocks Retry independently of effect reconciliation.

After recovery, a trusted owner can call `Store::close_interrupted_native(id, evidence)` or use `close-native-call ID --evidence "non-secret owner note" --confirm`. This pairs the original provider call ID with fixed `{"error":"interrupted"}` text. It does **not** assert success, failure or absence of I/O, change the invocation outcome/effect evidence, or ready/retry the agent. An `unknown` read remains visible in unresolved effects. Separate operator reconciliation remains available; it is not required for explicit read-only Retry once the pair is closed. CLI use requires closing the TUI first; in-process Store APIs are trusted-local, not authenticated RPC.

Closure validates the native identity and original provider proposal, durable run fence, task epoch/attempt, and inactive `needs_attention`/`cancelled` agent. Live calls and normally completed pairs are rejected. Schema 6 adds separate `native_calls.recovery_evidence`, returned in inspection metadata but never copied to provider context or FTS. Identical closure/evidence is idempotent, including after Retry; contradictory evidence is rejected. The fixed result, FTS projection, deferred-input flush and audit event commit atomically. Owner input and child notices arriving before closure remain ordered behind the call/result pair. Late worker output cannot replace the closure or leak content; immutable child task outcomes remain unchanged. Closure of a cancelled call does not make cancelled agents retryable.

Tests cover intent-only and started interruption, cancellation, reconciliation before/after closure, malformed/active/stale/forged identity rejection, repeated/conflicting evidence, Store reopen, exact provider context pairing, search indexing, queued input/notice order, late-result fencing, schema-5 upgrade/rollback, and the confirmed CLI workflow. The CLI fixture also verifies provider invocation IDs need not use the runtime's internal naming convention.

## Remaining work / next actions

1. **Ignore policy (next):** decide/document `.gitignore` semantics (including nested patterns and negation) before enabling CLI workflow. Until then, describe only explicit host prefixes and protected built-ins.
2. **Output workflow:** resolve the ~4 KiB runtime envelope under the 12 KiB context budget with deterministic tests before coding-workflow integration. Keep bounded, non-truncated-success behavior.
3. **Final acceptance and opt-in runtime integration:** preserve registered root/policy reconstruction and explicit owner grants; no ambient CWD or child inheritance. Keep default CLI/TUI without filesystem tools until ignore/output gates pass. Retain tests for per-agent grants/no child inheritance, exact call/result pairing after Store reopen, scope forgery, revocation while queued and during work, run/grant fencing, worker capacity across runtime restart, supervisor failure isolation, malformed proposals, output-size boundaries and child-notice ordering.

## Validation evidence

Parent-observed checks for the owner-configuration increment (latest rerun 2026-10-14): Rust 1.96.1 formatting, strict workspace Clippy, **140** locked workspace tests (including two helper entry points), locked build and Unix PTY smoke passed. Independent `demi-core` Rust 1.89.0 passed **82** tests. Baseline before implementation was **132** passing workspace tests. Added coverage includes v6→v7 preservation/rollback, fresh scopes and checked grants, persisted ignored prefixes, public-API malformed/unsupported descriptors and simulated changed boot/mount/inode/birth identity, missing/replaced/symlink roots, confirmed CLI configuration, and the registered path through end-to-end runtime read/list/search pairing and child denials. Independent Sol xhigh review round 1 found trailing slash/dot root spellings bypassed final-component-only symlink rejection, plus an unguarded Linux-only CLI success test. Whole-path no-symlink root opening, exact-same-inode replacement regressions and a Linux test guard fix these; the complete validation suite passed again. The first round-2 attempt was quota-blocked; after resumption, Sol re-review confirmed those fixes and identified Windows-incompatible `/explicit` core-test roots. Both fixtures now use absolute temporary-directory paths. Final report-only round 3 returned **CLEAN**. Review used the selector's `openai-codex/gpt-6.1-sol` at xhigh against the full configuration increment based on `28404526`; three completed rounds and two fix rounds. Non-Linux execution was not observed. No live provider or credential use; Wasmtime/Rig spikes were unchanged and not rerun. Historical recovery-increment Sol xhigh review was CLEAN in one round; that is separate from this increment. See [STATUS.md](../../STATUS.md) for commands and limits.

One 2026-10-14 full-suite validation attempt failed four unchanged loopback provider tests:

- `fragmented_interleaved_calls_usage_and_stable_result_identity_no_loop`: request count 2, expected 1 (`tests/support/tests.rs:114`).
- `deadline_and_task_abort_close_http_stream_without_retry`: request count 2, expected 1 (`:239`).
- `production_path_intent_before_request_atomic_result_reopen_and_attention`: request count 2, expected 1 (`:495`).
- `error_truncation_and_http_body_secret_are_not_exposed_or_retried`: `Transport`, expected `Truncated` (`:191`).

No provider code or fixtures changed in this increment. A focused `cargo +1.96.1 test -p demi-provider --test provider --locked` passed all 15 tests, followed by a passing full 140-test workspace run, core MSRV/build/PTY checks. The cause remains undiagnosed; baseline and earlier full runs passed, so this is an observed intermittent failure, not proven pre-existing or fixed. Preserve this qualification when reporting validation. Local raw logs: `/tmp/demi-workspace-provider-intermittent.log` and `/tmp/demi-provider-repeat.log` (ephemeral; the assertions above are the durable evidence).
