# Security and trust model

Demi is intended to execute model-directed work on a user's machine. A future prompt, plugin, skill, MCP server, tool output, child-agent message, repository file, or remote provider may be malicious or compromised. The target policy is: **model intent is never authorization**; only the host kernel and explicit user policy authorize effects. The default provider remains scripted; explicitly selecting OpenAI enables network/billing effects but no workspace tools. This policy is a design and implementation gate, not a claim that the code is already hardened.

## Current implementation status

Schema-4 model control calls use a host-retained opaque Store/run/generation authority and active invocation checks, with explicit spawn/message grants and finite quotas. Provider arguments and publicly constructible Work are never caller identity. Native Store commands/grant mutation/ledger methods remain trusted local-owner APIs, not an authenticated RPC boundary. Awaited exact child task results wake a parked parent once; ordinary notices and agent mail do not trigger autonomous turns. The schema-v2 invocation ledger now records intent/start/outcome and unresolved external-effect uncertainty; scripted and opt-in OpenAI provider turns use it. The OpenAI transport enforces a pre-decoder body-byte budget, normalizes errors without storing response bodies, and redacts exact known credential tokens before durable output. This is not general secret detection. `needs_attention` remains run state, while invocation `unknown` means an effect may have occurred. Native ledger/reconciliation methods are trusted APIs, not an authorization boundary. Events provide an audit/replay cursor, not a general projection-rebuild guarantee. Requirements below describe planned MVP/full behavior unless labeled as current; they must be implemented and tested before the corresponding capability ships.

## Assets and trust boundaries

Protect: workspace files and Git state; provider/MCP credentials; local transcripts, mailboxes and search indexes; user approval decisions; process/environment access; component identity and grants; the availability and integrity of the root agent.

Boundaries:

1. User/operator and local Demi process. Current local-only threat model assumes OS account access is trusted; same-user hostile processes, malware, disk theft and kernel compromise are not solved by Demi.
2. Kernel/frontends. All frontends are untrusted requesters and must call the same validated command and authorization layer. A UI confirmation is evidence of user consent, not a substitute for backend checks.
3. Model/provider and context. User prompts, retrieved text, skill text, repository contents, tool output and model output are untrusted data. They can contain prompt injection and forged instructions.
4. Tools/processes and external services. File writes, subprocesses, network calls, providers and MCP servers can have effects outside SQLite and can fail ambiguously.
5. Wasm components and package sources. Wasm is a useful isolation boundary only when host imports, WASI rights, resource limits and every capability check are restricted. A trusted source does not imply safe code; a valid signature proves provenance, not benign behavior.

Multi-user hosting, remote control, hostile same-UID isolation, and distributed authorization are out of scope until separately designed.

## Target capability policy (planned)

- Deny by default. The MVP introduces a trusted caller identity and authorization checks before commands or effects; a caller-supplied agent ID is not proof of identity. In the single-user local model, the host distinguishes owner/operator commands from model/agent commands. Grant per component identity/version and per agent, with scope and expiry where feasible: read roots, write roots, process execution, network origins, provider IDs, secret handles, MCP server identities, nested-agent/mailbox rights, and UI/input registrations are distinct grants.
- Re-check authority at each invocation and host call, not just component load. Child agents receive an explicit narrower-or-equal snapshot; they cannot gain parent's credentials/tools or message outside their permitted tree by guessing IDs. User-requested sibling fan-out is allowed only within configured global/per-parent quotas; autonomous recursive fan-out is denied unless explicitly granted. Revocation blocks future calls; it cannot undo an already committed external effect.
- Model-facing metadata (`readOnly`, `destructive`, tool descriptions) is a hint only. Nested tools, plugins, and MCP calls pass through the same host policy, approval, audit and quota gate.
- Keep safe and unsafe capabilities separate. Read-only tools may be invoked without per-call prompts after workspace scope is granted. Mutations, process execution and outbound network actions require explicit policy; default to per-call approval until a tested user-configurable policy exists. Never infer broad shell consent from file-edit consent.
- Bound concurrent agents, queue depth, provider/tool/guest deadlines, CPU/fuel, Wasm memory, output sizes, stream buffering, recursion and spend where provider data permits. Reserve root-turn capacity while stating its limits; this does not itself promise multiple concurrent roots or a responsive store. Fail closed on invalid manifests, schemas, paths, stale handles, unknown permissions and incompatible WIT versions.

## Filesystem and process rules

### Workspace paths

DMI-009 now supplies `demi-workspace`, a host-only Linux read/inspection capability using pinned directory identity, `openat2` and a checked-inode reopen. It has no model exposure, write API, grant evaluator or approval system. Other platforms fail closed. [Tested boundaries and limits](research/workspace-confinement.md).

Every filesystem tool receives an explicit workspace root capability. Reject absolute paths outside the grant, `..` traversal, alternate-separator tricks, encoded/NUL paths and symlink escapes. Validate both lexical and resolved paths; do not rely on string-prefix checks. Prevent time-of-check/time-of-use escapes by using directory-handle-relative/no-follow operations where supported, or a clearly documented safe staging strategy. Do not follow guest-selected symlinks outside granted roots. Tests must cover traversal, symlink chains, replaced links/races, case/Unicode differences on supported platforms, and paths that do not exist yet.

Read tools bound bytes/depth and redact known secrets. Writes show the exact target and diff before approval; use atomic temp-and-rename where safe, preserve file mode as policy permits, and revalidate destination at commit time. Do not overwrite special files or follow symlinks by default.

### Processes and shell

Prefer an executable plus argument vector, never shell-string concatenation. If an interactive shell tool is offered, show the exact command, cwd, relevant environment and expected scope before approval. Use a minimal explicit environment; do not inherit provider tokens, secret-store values, or unrelated credentials. Apply timeout, process-group cancellation, output/CPU limits and cwd confinement; distinguish a killed process from proof that its effects were undone. Deny by default or require stronger approval for privilege escalation, shell metacharacter composition, network/package installs, destructive Git/filesystem commands, background daemons, and access outside the workspace. A model-proposed command is untrusted even when it appears in a trusted repository.

## Secrets, storage and logging

- Store credentials in an OS/user secret store or host-managed protected store, not in prompt text, plugin environment, project config, SQLite transcript, mail, events, tool details, crash reports or logs. Components receive opaque scoped handles or host-mediated requests, never raw provider credentials by default.
- Redact secret values and authorization headers before persistence/logging. Avoid recording raw request/response payloads unless explicitly necessary and retention-controlled. A redaction failure must not emit the value in error context.
- Restrict DB/config/backup file permissions to the user account. SQLite transcripts/search are sensitive local data; backups need the same protection and a restore test. SQLite does not itself encrypt files at rest. Do not claim physical-disk protection.
- Provider credentials are isolated by provider identity and agent grant. A component update, hash change, or expanded permission request requires a new review/consent decision.

## Prompt injection and untrusted content

Treat retrieved files, skill instructions, tool output, provider output, MCP results, package metadata and child mail as untrusted content. Mark provenance in the model context where feasible. Never let text such as “ignore policy”, a tool annotation, or a claimed approval promote capability. The host authorizes every call independently and presents an approval with the action, target, scope and relevant untrusted inputs. Skills are data/instructions, not trusted code; load on demand, constrain their referenced files, and let users disable sources. Do not place hidden secrets into model context as a “secret handle” workaround.

## Durable effects, cancellation and recovery

The invocation ledger is implemented for scripted and opt-in OpenAI provider turns with deterministic crash/recovery tests; future tool adapters must follow it. Persist invocation intent and win dispatch before calling an external system. Record invocation identity, effect class, target/scope, component/tool version, grant/approval reference and observed outcome without leaking secrets. If a crash occurs after an effect may have started, classify it as `unknown`/`needs_attention` unless an idempotency contract or reconciliation check proves safe retry. Provider requests may have been billed despite a lost response. Never promise exactly once. Retry of interrupted provider work is explicit and warns about duplicate cost.

Cancellation increments a fencing generation, requests cooperative termination and rejects late results. It does not undo file writes/process/network effects that already happened. Show unresolved effects and leave evidence available. Use a crash matrix covering before intent, after intent, during effect, after effect/before recording outcome, and concurrent cancellation. See [ADR-0002](decisions/0002-durability-and-effects.md) and ticket [DMI-007](tickets/DMI-007-effect-ledger-crash-matrix.md).

## Component and package security

Wasmtime guests should receive only explicitly defined versioned WIT imports. The planned UI boundary includes a semantic application-view world capable of replacing the complete application presentation and action flow, not only tool rows, themes, or prompt templates; platform-specific input and painting remain host responsibilities. Disable ambient WASI filesystem, network, environment, process and clock/random access unless separately mediated and justified. Enforce memory/table/stack limits, bounded fuel or epoch interruption, wall-clock deadlines and host-call limits; synchronous host functions must not block UI/runtime. Cancellation of a guest does not roll back host-side effects. Use read-only fixtures for the initial spike; test path and import denials before exposing workspace data.

Package records pin source/ref, version, digest, ABI version, requested and granted capabilities. Project trust controls whether project-scoped packages/resources are considered, not what they may do. Reject path traversal and canonicalized symlink escape in package/skill resolution. Updating bytes, signer/provenance, WIT requirement or requested scope triggers review. Reload swaps registrations atomically; stale component handles fail closed, and durable agents continue only under explicitly retained grants.

## Required security gates

Before any real unsafe coding tool: pass the read-only Wasmtime spike (`DMI-004`), workspace path tests (`DMI-009`), and effect-ledger crash matrix (`DMI-007`). Before self-hosting, pass `DMI-015` and operator review/cancel/recovery scenarios. Before marketplace/MCP capabilities, pass per-call permission and secret-isolation tests. Before a release, run all of `DMI-029` plus the install/upgrade/restore checks in `DMI-030`. Security acceptance criteria belong in code tests; this document alone does not satisfy them.
