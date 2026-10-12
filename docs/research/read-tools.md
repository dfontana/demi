# DMI-008 read tools — delivered library increment and handoff

**Status: In progress.** The bounded primitive and opt-in library runtime path are implemented and tested. DMI-008 is not complete: there is no owner-facing workspace configuration in CLI/TUI, `.gitignore` policy is undecided, and the effective output budget is too small for a useful coding workflow without a deliberate design decision. Explicit owner closure of interrupted native proposals is now available through the Store and CLI; it preserves effect ambiguity and never replays work.

## Delivered

### Confined read primitives

`demi-workspace::readonly::ReadOnly` implements `read_file`, `list_files` and literal, case-sensitive `search` on the handle-pinned `Workspace` from DMI-009. It is not an authorization boundary by itself; direct calls require a trusted caller. It returns typed data marked untrusted.

- Reads are capped at 64 KiB. Traversal caps depth at 8, directories at 64, entries per directory at 512 and returned files at 256. Search charges a conservative 64 KiB per attempted file against 4 MiB, caps hits at 64 and emits at most 200 characters per matching line.
- Exact configured secret tokens are redacted before output and search matching. Common sensitive assignment lines are replaced; private-key blocks and protected paths are denied. This is not general secret detection: transformed, encoded, unrelated or otherwise unrecognized secrets can remain.
- Hidden components, common build/dependency directories, credential/private-key names and local database files are protected. Host-configured ignored prefixes can only narrow access and are matched by path component. Current policy is **explicit prefixes plus protected built-ins only**; `.gitignore` files are not parsed.
- Filesystem access requires Linux `openat2` and verified procfs and fails closed elsewhere. Cancellation is cooperative between operations; it cannot stop an already-blocked filesystem syscall. This is not an atomic snapshot against concurrent workspace changes.

### Native host and durable runtime integration

`demi_core::native::NativeToolHost` is a host-neutral synchronous interface. `demi-workspace::host::NativeReadHost` maps a fixed set of opaque scope strings to immutable `ReadOnly` capabilities. Its strict operation schemas expose no root/scope/grant override. Owner code must keep the same scope bound to the same root and policy across restarts, or issue a fresh scope if either changes; separate host instances have no shared binding registry.

Schema 5 adds durable per-agent workspace grants with epochs and native call records. `Store::set_workspace_grant` is a trusted local-owner API, not authenticated ACL/configuration. Grants are not inherited. A scope string is an opaque host registration key, not a path.

`Runtime::start_with_tools` is the explicit library opt-in. With both a host and an agent grant, the runtime advertises and dispatches the three read operations. `Runtime::start` has no host; existing CLI/TUI entry points use that path and remain unchanged with **no filesystem exposure**. There is no CLI command/configuration for registering a root or granting/revoking access.

For a single accepted read call, the runtime commits proposal and durable intent before I/O; the host receives a stable `native:<run-id>` invocation ID, separate from the provider's `call.id`. The exact call ID is used for the paired tool result. A call with no grant, invalid schema, or stale grant is paired with a structured denial without filesystem dispatch. Successful output is untrusted. `Invocation.native_call` exposes call ID, `pending`/`output`/`error` status, allowlisted error code and optional owner closure evidence; file content is in the paired transcript/result, not the inspection metadata.

The grant/run fence is checked on the actual blocking worker after it has acquired a bounded permit and started executing, then checked again at result commit. This closes the queued-revocation gap: revocation while waiting for capacity prevents the host call. If revocation or cancellation occurs after an authorized filesystem syscall begins, the syscall cannot be preempted; the final fence prevents stale/revoked content from being published. A started but unobserved call is ambiguous and is never automatically replayed.

Native blocking permits are shared among clones and runtime generations of the same `Store`; a tools-enabled runtime fixes capacity on first use to `max_workers + 1`, and a later changed capacity is rejected. A permit remains held by the blocking closure even if its async supervisor is aborted, preventing a detached worker from escaping the configured bound.

Native calls accept one tool proposal per provider round and share the same finite per-task tool-round budget as control calls. Child notices and queued input are appended only after the assistant-call/tool-result pair so the provider context preserves ordering. `Invocation.native_call` is deliberately non-content metadata. Deterministic tests cover end-to-end pairing, denied/no-inheritance and explicit grants, scope forgery, revocation/capacity races, Store/runtime restart behavior, migration rollback, blocking-worker failure isolation, durable invocation-ID separation and notification ordering.

## Effective output limit and workflow gap

The read primitive and `NativeReadHost` each allow a serialized reply up to 16 KiB. The runtime applies a tighter ~4 KiB serialized tool-result envelope cap to leave room in the current 12 KiB provider projection for the call, JSON escaping and neighboring context. A larger otherwise-valid host output becomes a structured `limit` result rather than partial success. Thus the documented 16 KiB primitive limit is **not** the effective end-to-end budget.

Before implementing a coding workflow, choose a practical and testable policy: for example, smaller explicit read limits plus paging/ranged reads, a revised context allocation, or another bounded result protocol. Do not remove the cap without accounting for the total provider request budget and paired-call context.

## Explicit interrupted-call closure — never replay

Provider proposals and native invocation intent are durable before host work. Recovery classifies intent-only calls as `not_started` and started calls as `unknown`; cancellation similarly preserves started-call ambiguity. Neither path calls the host again. A missing native result blocks Retry independently of effect reconciliation.

After recovery, a trusted owner can call `Store::close_interrupted_native(id, evidence)` or use `close-native-call ID --evidence "non-secret owner note" --confirm`. This pairs the original provider call ID with fixed `{"error":"interrupted"}` text. It does **not** assert success, failure or absence of I/O, change the invocation outcome/effect evidence, or ready/retry the agent. An `unknown` read remains visible in unresolved effects. Separate operator reconciliation remains available; it is not required for explicit read-only Retry once the pair is closed. CLI use requires closing the TUI first; in-process Store APIs are trusted-local, not authenticated RPC.

Closure validates the native identity and original provider proposal, durable run fence, task epoch/attempt, and inactive `needs_attention`/`cancelled` agent. Live calls and normally completed pairs are rejected. Schema 6 adds separate `native_calls.recovery_evidence`, returned in inspection metadata but never copied to provider context or FTS. Identical closure/evidence is idempotent, including after Retry; contradictory evidence is rejected. The fixed result, FTS projection, deferred-input flush and audit event commit atomically. Owner input and child notices arriving before closure remain ordered behind the call/result pair. Late worker output cannot replace the closure or leak content; immutable child task outcomes remain unchanged. Closure of a cancelled call does not make cancelled agents retryable.

Tests cover intent-only and started interruption, cancellation, reconciliation before/after closure, malformed/active/stale/forged identity rejection, repeated/conflicting evidence, Store reopen, exact provider context pairing, search indexing, queued input/notice order, late-result fencing, schema-5 upgrade/rollback, and the confirmed CLI workflow. The CLI fixture also verifies provider invocation IDs need not use the runtime's internal naming convention.

## Remaining work / next actions

1. **Owner configuration:** design explicit workspace registration and grant/revoke CLI/config APIs. Persist or otherwise reliably reconstruct a stable opaque scope-to-root/policy binding; changing root or policy must require a fresh scope and deliberate grant updates. Do not use ambient CWD; do not inherit a grant to children. Keep the current default CLI/TUI without filesystem tools until this interface is complete.
2. **Ignore policy:** decide/document `.gitignore` semantics (including nested patterns and negation) before enabling CLI workflow. Until then, describe only explicit host prefixes and protected built-ins.
3. **Output workflow:** resolve the ~4 KiB runtime envelope under the 12 KiB context budget with deterministic tests before coding-workflow integration. Keep bounded, non-truncated-success behavior.
4. **Final acceptance:** retain tests for per-agent grants/no child inheritance, exact call/result pairing after Store reopen, scope forgery, revocation while queued and during work, run/grant fencing, worker capacity across runtime restart, supervisor failure isolation, malformed proposals, output-size boundaries and child-notice ordering.

## Validation evidence

Parent-observed workspace checks for this bounded increment: Rust 1.96.1 formatting, strict workspace Clippy, **132** locked workspace tests (including two helper entry points), locked workspace build and Unix PTY smoke all passed. The independent `demi-core` Rust 1.89.0 suite passed **80** tests. No live provider or credential use. An independent Sol xhigh review of the recovery API, migration, ordering, CLI and related documentation returned CLEAN in one round. Historical Wasmtime/Rig spike evidence was not rerun for this increment; see [STATUS.md](../../STATUS.md) for exact commands and evidence dates.
