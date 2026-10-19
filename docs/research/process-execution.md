# DMI-010 bounded native process execution contract

## Supersession: legacy Process design, not the target shell

[ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md) supersedes this document's **native policy and product design**, including registration/eligibility grants, separate three-term approval/review/dispatch, fixed allowlisted argv/environment, mandatory bounded deadline/capture, startup scheduling and mandatory operator closure/reconciliation. The detailed requirements and implementation sequence below preserve the originally accepted design and still-shipped legacy contract; they are **not prerequisites or normative law for its replacement**. Later bounded library/product acceptance is in [process-implementation.md](process-implementation.md) and [process-product.md](process-product.md).

The target executes ordinary Unix shell text in the assigned cwd, with an optional agent timeout in **seconds**; omission means **no deadline**. It fully inherits the launch environment (including credentials there), without unrelated open DB/provider descriptors. Full stdout/stderr is captured in private temporary files with **no harness log-size cap**; capture/write/disk-full failures must be surfaced. Bounded first/last excerpts, deterministic omission markers and file locations reach the model/TUI; bounded results and observed outcomes are durable, full logs ephemeral. Missing artifacts do not make a recorded outcome uncertain, and surviving logs do not prove unrecorded completion. No deadline/unbounded disk use are deliberate risks, not resource-safety guarantees. Cancellation/timeout requests termination, never rollback or guaranteed containment of escaped descendants.

Ordinary native authority is not confinement or a grant to guests, extensions, RPC or MCP. Persist intent before external work, preserve known observations/provenance/ordering and generation fences, reopen paused, never blindly replay uncertainty, and offer explicit user Retry as a **new linked attempt**, Stop or agent-led recovery without mandatory evidence-string repair. No exactly-once claim is introduced. Old pending approvals must be migrated/explicitly handled, never auto-executed under the new policy. No runtime change or live/credential authorization is made here.

## Original accepted design checkpoint

**Status: accepted design (2026-10-17); not accepted implementation.**
Based on accepted product Write checkpoint `ff0eefbe`. Fresh independent Sol xhigh
review returned exact **CLEAN** in round 3, after two documentation fix rounds:
mandatory terminal `execve`/`execveat` without shell fallback, and preservation of
parked `Intent` across recovery. Quota-blocked launches returned no verdict and
are not counted as reviews. The coordinator accepts this contract before executor
implementation. No executor, process tool, owner command, schema change or executed
acceptance matrix is delivered here. Existing Write acceptance does not accept Process.

At this historical checkpoint this was the canonical design/API handoff for the remaining DMI-010
process vertical. [DMI-010](../tickets/done/DMI-010-approved-write-and-process-tools.md)
was partial then; later acceptance completed its bounded Linux legacy scope, not the ADR-0005 replacement. Read this alongside [security](../SECURITY.md),
[ADR-0002](../decisions/0002-durability-and-effects.md),
[ADR-0003](../decisions/0003-wasm-capability-boundary.md), and the accepted
[Write lifecycle](approved-effects.md#product-write-activation-dmi-010).
The original decision treated this as a bounded native adapter, not a new isolation boundary
or production Wasmtime/WIT host. ADR-0005 subsequently changed the native product policy.

## 1. Scope and authority: useful, explicitly unsandboxed

The MVP supports one approved, noninteractive executable/argv invocation at a
time per existing agent turn, suitable for ordinary local build/test tools and
their cooperating children. It adds no agent subprocesses, shell-string tool,
PTY, daemon management, package manager, sandbox framework, general capability
registry, or implicit execution policy. Defaults/demo remain Process-disabled.

**A process runs as the Demi OS user. An initial cwd is not confinement.** Even
with `env_clear`, an executable, Cargo build script, test, interpreter, or child
can read/write the same user's files (including credentials), traverse outside
cwd, use network, launch other programs, or communicate with local services.
The Read/Write path filter and `.gitignore` are not process restrictions.
Neither executable allowlisting, `cargo --offline`, process groups, nor
`no_new_privs` is a filesystem/network sandbox. Provider credentials are not
passed in the environment or descriptors, but this does **not** make credentials
in same-user files inaccessible. Do not run untrusted repositories expecting
isolation; use a separately managed isolated OS environment if that is required.

Consequently every exact Process approval must separately acknowledge:

1. **Ambient authority:** same-user filesystem/child-process authority outside
   the registered cwd; repository/build/test code is executable code.
2. **Network:** unrestricted ambient process network authority, including children
   and local services. This is distinct from selecting a network provider.
3. **Output disclosure:** bounded process output may be sensitive, will be stored
   in ordinary conversation/search, and may reach the selected provider on a
   separately started follow-up turn.

These are required terms in the immutable typed request, not model-supplied
booleans or a claim that consent already exists. The owner's separate affirmative
inputs followed by the exact request decision constitute approval of those terms.
A Write approval, Process eligibility grant, workspace registration, startup flag,
provider selection, or tool proposal is **not** any of these acknowledgments.
There is no blanket/session auto-approval. A requested `no_network`, confined
filesystem, credential isolation, or guaranteed descendant containment restriction
is **unsupported and rejected**, never silently weakened to this mode.

For the initial executable reject root/effective-UID-0 operation, setuid/setgid
files, Linux file capabilities, and unsupported privilege metadata; set
`no_new_privs` before exec. This prevents specified privilege transitions, not all
ways to exercise the existing user's authority. No special shell or privileged
operation is disguised as a safe build tool: owner policy explicitly lists every
allowed initial executable, and private review displays its full path and every
argument. If the owner lists an ordinary shell/interpreter, `-c`/script arguments
are visible executable instructions requiring the same strong consent; the host
never constructs a shell string. Children/build scripts can invoke interpreters
without being individually allowlisted; the ambient-authority acknowledgment
explicitly covers this. Initial privilege-escalating execution is not an MVP mode.

### Platform boundary

Only Linux and macOS are targets; no Windows branches/tests/packaging. The first
executor is **Linux-only** because persisted cwd identity already depends on the
Linux workspace backend. macOS process startup/preflight/grant reconstruction and
execution fail closed before provider construction or durable start. Core-only
stored-state inspection, revoke, denial/closure/reconciliation need no executor.
Unix process-group APIs alone do not establish macOS cwd/executable parity.

Linux additionally requires the existing registered-root facilities, verified
procfs, ELF executable handling, `no_new_privs`, close-on-exec descriptor sweeping,
and non-reaping child-exit observation. Missing required capabilities fail closed;
there is no ambient pathname or direct-child-only fallback. Validate macOS
conditionally when a real backend exists; Linux tests are not macOS evidence.

## 2. Input and immutable owner request

### Owner-selected startup policy

Add a small strict `ProcessPolicyV1` JSON file, selected by an **absolute** owner
CLI path, not repository discovery or model input. It is a startup configuration
snapshot, not a new database registry or permission:

```text
ProcessPolicyV1 {
  version: 1,
  executables: Vec<AbsolutePath>,  // 1..=8 permitted initial executables
  path: Vec<AbsoluteDirectory>,   // 1..=8 ordered PATH entries for child tools
  home: AbsoluteDirectory,
  cargo_home: AbsoluteDirectory,
  tmpdir: AbsoluteDirectory,
  authority: "same-user-unconfined",
  network: "ambient-unrestricted",
  output: "provider-context"
}
```

All directories must already exist. Require `home`, `cargo_home`, and `tmpdir`
under the registered root with no symlinks/mount escape; use deliberately prepared
non-secret build/cache directories, not inherited user home/Cargo credentials.
They need not be empty and are not protected from the process. PATH/toolchain
locations may be outside the workspace, deliberately selected by the owner. No
parent PATH/HOME, shell startup file, environment expansion, or credential lookup
is consulted. Direct real toolchain binaries avoid dependence on rustup shims;
symlink/script entrypoints are not supported. Installed toolchains commonly use
symlinks: configure the actual absolute ELF path deliberately, not an automatic
`which`, `canonicalize`, or PATH search. Allowlist membership is exact path bytes.

The file is at most 16 KiB. Reject unknown/duplicate fields, non-object syntax,
trailing JSON, unsupported versions/modes, duplicate executables, empty PATH
entries, `:` inside a PATH entry, NUL/control characters, and relative/`.`/`..`
path spellings. Check workspace-contained directories using pinned relative
resolution, never a string-prefix test. Initial executable paths are at most 128
UTF-8 bytes; other policy paths at most 1024.
All paths are opened without symlinks and checked at startup and fresh preflight.
The complete approval bound below may reject an otherwise valid large policy.
Owner-supplied configuration is sensitive local input; fixed errors never echo it.

### Model tool and parser

The one fixed definition is `run_process`: **request approval**, not execution.
Model arguments are exactly this object. Define the host-neutral wire type and
strict bounded parser in `demi_core::process` so provider pair validation and the
native mapper share it rather than introducing a core → adapter dependency:

```text
ProcessArguments { executable: String, argv: Vec<String>, timeout_ms: u32 }
```

`argv` excludes argv[0]; the host sets argv[0] to the approved original absolute
executable path. No model-selected cwd, environment, scope, policy, approval ID,
output routing, shell interpolation, stdin, or background flag. Cwd is exactly
the selected registered root for this MVP; subdirectory selection is later work.

Keep existing core proposal ceilings: one call, argument JSON at most 2048 bytes,
serialized provider proposal at most 4096 bytes. Strict object parsing rejects
unknown/duplicate fields, arrays in place of objects, wrong types and trailing
input. Require 0..=32 arguments, each at most 512 UTF-8 bytes and at most 1024
argument bytes total; empty individual arguments are valid, NUL is not. Controls
in arguments are data, never terminal commands; review escapes them. Shell
metacharacters are passed literally, unless the explicitly selected executable
itself interprets them. `timeout_ms` is an integer in `1..=300_000`; the tool
schema recommends 120_000 but the parser supplies no hidden default. The core wire
parser checks absolute lexical executable syntax only; filesystem identity and
owner allowlist membership remain adapter preflight responsibilities.

### Exact request and identity

`demi_workspace::process` owns strict canonical encoding/inspection/preflight of:

```text
ProcessParametersV1 {
  policy: ProcessPolicyV1,
  registration_root: String,
  registration_descriptor: String,
  executable_identity: ExecutableIdentityV1,
  argv: Vec<String>,
  env: Vec<(String, String)>,      // exact ordered, duplicate-free values below
  timeout_ms: u32,
  limits_version: "process-limits-v1",
  required_acknowledgments: [ambient_authority, unrestricted_network, provider_output]
}
ApprovalRequest {
  invocation_id: HOST_MINTED_ID, kind: Process, operation: "run_process",
  target: ORIGINAL_ABSOLUTE_EXECUTABLE, parameters: CANONICAL_BYTES,
  version: "native-process-v1", scope: SELECTED_WORKSPACE_ID
}
```

The existing scope/operation/target/ID/version 128-byte and parameters 16-KiB
ceilings remain. Serialization overflow rejects the whole proposal; never truncate
approval material. Freeze the normalized policy, exact environment, selected
executable identity and registered root/descriptor in parameters. No policy-file
path is needed at review/dispatch; later edits to the startup file cannot alter an
already parked request. Its allowlist is not a mutable authorization shortcut.

`ExecutableIdentityV1` records the Linux boot/device/mount/inode/birth-time tuple,
size, mtime/ctime, owner/group/mode and checked executable/privilege metadata from
the **same pinned regular-file handle**. Reject non-ELF files, special files,
missing identity support and forbidden privilege metadata before effect start.
A fresh matching pinned handle is used for actual exec; never check one path then
execute a separately reopened path. The Linux adapter may use the verified
`/proc/self/fd/N` route for the pinned ELF or `execveat` on the pinned fd, with
explicit argv[0]. Keep the handle through exec setup, close-on-exec afterward.
Configure `std::process::Command` only for child setup and register a mandatory
**FINAL** `pre_exec` callback after every other setup callback; register no later
callback. That terminal callback directly invokes the async-signal-safe
`execve`/`execveat` with prebuilt, null-terminated `argv`/`envp`; all C strings and
pointer arrays are allocated before fork and remain valid in the child. The
callback performs no allocation or other non-async-signal-safe work. Successful
exec replaces the child and cannot return; on failure the callback must return
`io::Error::last_os_error()` through std's existing spawn-error pipe, never
`Ok(())`. Thus std **MUST NEVER** reach libc `execvp` after either a successful or
failed attempt (in particular on `ENOEXEC`); no shell fallback is permitted. No
custom fork/exec framework is needed. The cwd uses the
freshly reconstructed pinned root fd via child `fchdir`, not `current_dir` on a
previously checked ambient pathname.

This binds the initial executable inode and checked metadata, **not** a content
hash, dynamic loader/libraries, child executable identities, or repository snapshot.
Changes require fresh review when observed; hostile same-user in-place mutation
and changes after the last check are not excluded. Registration has the existing
reboot/root-replacement semantics. The child starts in the approved pinned
directory even if a pathname is replaced later; that is not ongoing confinement.

### Native adapter API

Keep the following in `demi_workspace::process`; all returned reviews are private:

- `preflight(&Store, scope, approval_id, &ProcessArguments, &ProcessPolicyV1)
  -> Result<ApprovalRequest>` validates/reconstructs on a joined blocking stage,
  without approval, persistence or execution.
- `inspect(&ApprovalRequest) -> Result<ProcessReview>` checks Process kind/name/
  version, strict canonical bytes, bounds, exact required terms, allowlist membership,
  target/argv correspondence and **recomputes the exact environment from policy**.
  It performs no current-filesystem or authorization check. Never accept an extra
  environment entry merely because it appears in otherwise well-typed parameters.
- `model::revalidate_parked(&Store, approval_id) -> Result<ProcessReview>` loads the
  persisted original successful provider proposal, validates its independent IDs,
  exact executable/argv/timeout mapping and request equality, then freshly repeats
  registration/policy/directory/executable identity checks. Like file-edit review,
  this is observation, not run/grant/decision authority. Existing bounded provider
  lookup can be shared; no new lookup service is required.
- `NativeProcessProposalHost::new(scope, policy)` implements `ApprovalProposalHost`
  with fixed Process/`run_process`; `.with_advertisement()` is explicit opt-in.
  It checks token scope/kind/liveness before invoking shared preflight.
- `ApprovedNativeProcessHost::default()` implements `ApprovedProcessHost`; it
  checks Store/receipt identity, current liveness and persisted mapping, then uses
  the policy in the exact request, not a newly read startup file. It owns/join-drains
  execution and returns only a typed observation; it never finalizes the receipt.

`ProcessReview` contains the exact request and decoded private policy/argv/env/
root/executable/limits for escaped owner display. Do not derive a public projection
from it. All fallible adapter boundaries return fixed safe errors.

### Exact environment and descriptor inheritance

Call `env_clear`. The only variables are the following fixed values plus explicit
policy paths; no optional arbitrary environment map in v1:

```text
PATH = join(policy.path, ":")
HOME = policy.home
CARGO_HOME = policy.cargo_home
TMPDIR = policy.tmpdir
LANG = C
LC_ALL = C
TERM = dumb
CARGO_TERM_COLOR = never
GIT_TERMINAL_PROMPT = 0
```

No `OPENAI_*`, provider tokens, secret-store values, proxy credentials, SSH agents,
Git credential overrides, `LD_*`, `DYLD_*`, `RUSTFLAGS`, `RUSTC_WRAPPER`, or ambient
`RUSTUP_HOME` are inherited. Policy paths/values are owner-private request material,
not a secret injection API; reject requests for additional variables. `cargo
--offline build/test --locked` with prepared local caches is a supported workflow,
not a security guarantee. Build scripts/tests and child tools retain ambient
same-user/network authority and can read Cargo configuration from disk.

Stdin is `/dev/null`; stdout/stderr are pipes; no terminal, interactive prompt or
live raw-output stream. The child inherits no Store, provider socket, secret file,
or unrelated library fd. Use close-on-exec for all non-stdio descriptors (including
an explicit Linux sweep to cover unrelated non-CLOEXEC native-caller fds); only the
pinned exec/cwd/setup handles survive until the necessary setup step, not into the
executed program. Test this, not merely Rust's usual CLOEXEC conventions. The
spawn setup must use prebuilt data and async-signal-safe operations only after
fork: no allocator, locks, logging, SQLite, path resolution or Rust panic there.
Reuse std/Rustix APIs instead of implementing a fork/exec framework. Rustix 1.1.5
supplies wait/resource/process primitives but not `close_range`: add an explicit
Linux-adapter dependency on the already locked `libc` package for a small reviewed
`close_range(3, UINT_MAX, CLOSE_RANGE_CLOEXEC)` call. Do not close setup/error-pipe
fds prematurely or use a `/proc` enumeration with a descriptor-leak race. Unsupported
kernel/libc capability fails closed; no unsafe syscall code enters the kernel crate.

## 3. Durable lifecycle and smallest safe core extension

Do **not** add a process ledger or copy the Write scheduler/approval framework.
`effect_grants` and `approvals` already support `Process`; `approval_calls` already
has generic correlation/result storage. The obstruction is hardcoded Write in
`store/approval_calls.rs` admission/parking and `runtime.rs` routing/fixed results.
Generalize those narrow points while retaining all accepted Write entrypoints.

### Proposed shared core API

These names/types are the canonical implementation contract; keep OS details in
`demi-workspace`, all SQLite on the Store worker, and core MSRV 1.89:

- `ApprovalProposal`: the existing opaque Store/run/provider/ID/scope/epoch token
  generalized with immutable host-selected `EffectKind`. Expose `kind`, `scope`,
  `approval_id`, `response`; no public constructor/authority fields. Keep
  `WriteProposal` as a compatibility alias and enforce Write in its old methods.
- `begin_approval_proposal(authority, provider_id, response, kind)`,
  `approval_proposal_live(token)`, `park_bound_approval_proposal(token, request)`.
  Reuse existing genuine provider/task/selection, call-family uniqueness, tool
  budget, outstanding-effect and captured-epoch checks. Existing
  `begin_write_proposal`/`write_proposal_live`/`park_write_proposal` delegate with
  explicit Write-only checks. The older trusted `park_approval_proposal` can share
  the same kind-aware implementation, without claiming pre-observation admission.
- `ApprovalProposalHost` with host-declared `kind`, `operation`, optional
  `ApprovalProposalAdvertisement { kind, scope, definition }`, and
  `preflight(&Store, &ApprovalProposal) -> Result<ApprovalRequest>`.
  Adapt existing `WriteProposalHost` to it internally with fixed Write. One shared
  registered-host validator/routing path; a closed pair of optional Write/Process
  routes, not an extensible registry. Reserve `run_process` for Process. Scope,
  kind and definition are snapshotted before recovery; the current matching grant
  is checked each turn and again before host entry/transactional park.
- `ProcessStop`: Clone, opaque runtime-owned cooperative stop token exposing only
  `is_requested()`. The process worker checks this flag at each bounded poll; it is not authority
  or a replacement for `parked_dispatch_live`.
- `ApprovedProcessHost::execute(&Store, &ParkedDispatch, ProcessStop)
  -> Result<ProcessObservation>`. Borrow the non-Clone receipt; the runtime alone
  finalizes. Reuse the existing effect queue, active map, single-winner admission,
  worker joining and supervisor lease with a small closed Write/Process enum.
- `complete_parked_process(&ParkedDispatch, ProcessObservation) -> Result<bool>`
  accepts only Process receipts and validates the bounded typed observation.
  Existing `complete_parked_effect` remains the **Write-only** fixed `{"ok":true}`
  wrapper. Both share one transactional pair/run/mail completion helper.
  `fail_parked_effect`, denial and interrupted closure remain kind-independent.

Every dispatch API/host adapter must check its expected kind before start: a Write
runtime cannot send a Process receipt to a writer or vice versa. Do not merely
remove `request.kind == Write` and let fixed Write success accept arbitrary JSON.
Do not let generic ledger start/completion or schema-8 decisions bypass parked IDs.

### Sequence and fences

1. Provider turns propose only. Before filesystem/process preflight, use genuine
   Store-bound run authority and the **Process** grant to mint the token, capturing
   grant epoch and original provider invocation/call IDs. Children inherit no
   Read/Write/Process grant; each kind has an independent epoch.
2. Trusted preflight validates policy, original strict model arguments, registered
   cwd and pinned executable, building exact private request bytes. It joins all
   blocking observation work even on cancel/error. No process starts here.
3. One transaction stores the successful original provider response/call, private
   approval, unsafe `Intent` and `waiting_approval`, checking captured Process
   epoch and run/task/generation. This is a durable parked phase, not an interrupted
   dispatch: the request is pending, the invocation is `Intent`, and the run/agent
   remain `waiting_approval`. No worker remains occupied after parking.
4. Offline private owner review freshly checks original proposal correspondence,
   exact persisted request, registration and executable. After explicit separate
   acknowledgment inputs, revalidate again, then approve the exact request under
   current Process grant/run fences. Pending and Approved parked requests preserve
   the same immutable request and decision across reopen/recover; approval remains
   inert, with no dispatch or `NotStarted` reclassification. Denial pairs the
   existing fixed error before deferred user/child mail; abort makes no decision.
   Neither starts an executor or provider.
5. Separate provider-free owner dispatch checks exact scope/kind/mapping and fresh
   policy/root/executable state **before** durable start. The later explicit
   dispatch of that exact request still competes at the existing transactional
   `start_parked_effect`, the sole single-winner admission that commits `Started`
   and run `running` before any spawn. Admission is acceptance, not completion;
   capacity denial is not a queued replay. Only the admitted borrowed receipt can
   reach the executor.
6. Recheck live Store identity/run/task/generation/Process scope+epoch immediately
   before spawn. A fence in the final check-to-spawn gap can still race effects;
   cancellation is not rollback. Poll liveness at most every 25 ms during work;
   Store errors fail closed by requesting termination and preserving ambiguity.
   Shutdown/Drop explicitly request stop even in provider-free mode; they must not
   rely on the existing provider-only scheduling tick to detect revoked processes.
7. After process/group cleanup, pipe closure and direct-child reap, the runtime
   atomically commits a live typed result under the **original** provider call ID,
   consumes claimed mail, completes the run, and readies the follow-up. Pairing
   precedes deferred user input/child mail. Follow-up provider startup is separate.

Any Process regrant/revoke, even same-scope regrant, fences captured work exactly
as Write does; changing Read or Write alone does not mutate the Process epoch.
Run cancellation/task replacement and Process grant are independent fences, both
required at result commit. Keep provenance: provider invocation ID, effect/approval
ID, provider call ID, agent/run/generation and task epoch/attempt remain distinct.
No prefix/ID spelling is authority. Late results cannot ready a fenced agent,
append a new pair, consume/reorder newer mail, or rehabilitate an old approval.

## 4. Execution, output and outcome contract

### Termination and ownership

The worker owns the direct child, a fresh process group (PGID = child PID), pipes
and cleanup guard from spawn until join. No agent subprocess is created. Cargo,
build scripts and tests may create ordinary subprocess children within that group.
Do not use `wait_with_output`, serial full-pipe reads, unbounded channels, detached
reader tasks, or an outer future timeout that drops the child.

Reference bounded Linux implementation: a joined blocking worker owns nonblocking
pipes and alternates bounded reads using `poll`, observes child exit without
reaping (`waitid`/`WNOWAIT`), and handles a cooperative stop flag/deadline. Poll
sleeps at most 25 ms and drains neither pipe to starvation. This avoids extra
unjoined drain threads. A child-ownership guard on the blocking worker handles
error/panic cleanup. Keep all blocking exec/wait/cleanup off the async executor.
An async liveness monitor must always request stop and await that worker on every
return path, including Store errors; the runtime never aborts admitted effect work.

- Wall deadline begins immediately before spawn attempt and is the exact approved
  `timeout_ms`; spawn/setup time counts. On deadline, output overflow, cancel,
  revoke/regrant, shutdown or Runtime Drop: request termination, send SIGTERM to
  the owned group, wait at most **250 ms**, then SIGKILL if necessary. Normal leader
  exit also triggers cleanup of remaining group members; background work is not
  a supported continuing service. Allow **1000 ms** for post-stop/exit pipe drain,
  then close read ends and record incompleteness/ambiguity rather than hang on an
  inherited pipe. Finish direct-child wait/reap before returning.
- Observe leader exit without releasing its PID until the last group signal has
  been sent; **never signal a numeric PGID after reaping its leader**. Never persist
  a PID as restart authority or kill a stored PID on recovery. Group identity/PID
  reuse must be covered by implementation review and deterministic tests.
- Set core-dump limit to zero; per-process CPU soft limit is
  `ceil(timeout_ms / 1000)` seconds, hard limit one second greater. This is inherited
  per-process CPU protection, not an aggregate child CPU/RSS/process-count/disk
  quota. No cgroups, namespace, seccomp, or macOS sandbox claim is made.
- Runtime-owned work retains Store ownership, the supervisor lease, and its
  root/child active slot until termination/drain/reap/join, even after a durable
  fence. Shutdown requests stop and fences, then joins; Runtime Drop requests the
  same path but cannot synchronously await it. Dropping an admission response
  after winning start does not drop the worker. Direct trait callers must await
  and finalize their own receipt; arbitrary host-future drop has no blanket safety
  guarantee. Concrete worker-panic paths must terminate/reap before join resolves.

These are bounded stop/drain **policies**, not a guarantee that every kernel syscall
returns on time. Uninterruptible exec/I/O/wait or a noncooperative trusted host can
block join; never release capacity/lease or declare completion to hide it. SIGKILL
of Demi, power loss, Tokio teardown or OS failure can lose observation/reaping and
leave orphaned children. Processes may deliberately escape the group (`setsid`,
`setpgid`, daemon/service delegation); same-user authority permits this. Such
escapes are outside supported cooperating build/test behavior, cannot be reliably
contained/detected here, and can outlive cancellation. The approval warning must
state this limitation. Do not advertise guaranteed whole-tree termination.

### Bounded capture and provider projection

Use one 4096-byte raw capture budget per stream: first 2048 bytes plus a 2048-byte
tail ring, non-overlapping for short output. Track each stream's observed byte count,
saturating at **1 MiB + 1** and marking saturation as a lower bound, not an exact
count. A saturating sum exceeding **1 MiB total emitted bytes** requests termination
with `output_limit`. Capture is not an output log: discard intervening bytes while
counting/draining, never allocate proportional to total output or spool raw output
to disk. Continue bounded draining during termination to avoid pipe deadlock.

Canonical core result types (no OS handles or arbitrary error strings):

```text
ProcessTermination = Exited { code: u8 } | Signaled { signal: u8 }
                   | TimedOut | OutputLimit
ProcessStream { head: Vec<u8>, tail: Vec<u8>, total_bytes: u64,
                count_saturated: bool }
ProcessObservation { termination: ProcessTermination,
                     stdout: ProcessStream, stderr: ProcessStream }
```

A host may return an observation only after successful direct-child reap, group
stop procedure and complete pipe EOF. If EOF/wait/cleanup cannot be established,
return a fixed error/unknown instead; bounded prefixes do not prove completion.
The core checks capture sizes, non-overlap/count coherence, saturation flags,
termination values, combined counts and receipt kind. `OutputLimit` requires a
count sum above 1 MiB; exit/signal observations cannot claim a completed normal
run after that limit. If timeout/overflow coincide, use the first observed stop
reason (overflow wins an equal-poll tie); a later run/grant fence overrides both
and makes the result unpublishable. No host-selected call ID or arbitrary JSON.

Render captures as UTF-8 with replacement for invalid bytes, mark that encoding,
and explicitly report omission and exact-count versus saturated-lower-bound status.
The serializer may further shorten displayed head/tail on Unicode boundaries,
with omission flags, until the **entire data JSON
is at most 16 KiB** (hostile control bytes expand); it must not mislabel shortened
output as complete. Wrap in `{"untrusted":true,"data":...}` with fixed version,
termination, `command_succeeded` (true only for exit 0), captures/counts/omission
fields. Entire exact-call `ToolResult` envelope stays within **36 KiB**; current
64-KiB/16-entry context and active-pair preservation stay unchanged. An impossible
encoding/bounds failure is unknown, not a truncated-success substitute.

`provider::valid_context` currently allows large structured results **only for
native Read names**. Add one narrowly validated `run_process` case using the strict
process proposal/result validators and same bounded untrusted wrapper. Do not
relax all tool results, reuse Read authority, change the wire depth rules, or let
an arbitrary host enlarge ordinary 12-KiB messages. Include a direct provider
loopback follow-up fixture for the new exact pair, no live provider required.

The private policy/environment/root/identity/acknowledgment request never enters
provider context, events, FTS or logs. Original model executable/argv arguments
already are ordinary potentially sensitive context, not a secret channel. Only
output explicitly authorized by the owner terms becomes ordinary tool-result
context, transcript and FTS; raw bounded content may contain secrets. No general
redaction guarantee, safe-output classifier, or private-output mode is offered in
v1; owners unable to authorize disclosure must deny/abort. Known provider token
redaction elsewhere is not a process-output safety boundary. Do not stream raw
output to TUI/logs/progress. Private review renders ASCII escapes with a 128-KiB
complete display bound; errors/panics use fixed codes, never `io::Error`, stderr,
request bytes, paths, error chains or backtraces. Executable stderr is process
**result content**, not an exception message to log. CLI dispatch prints only a
fixed terminal summary; ordinary transcript/provider projection is the result path.

### Known observations versus unknown effects

- Live, completely observed exit **0 or nonzero**, signal exit, enforced timeout,
  or output-limit stop commits `Succeeded` in the invocation ledger **meaning the
  invocation was observed**, not that the command/tests succeeded or effects were
  undone. The typed termination/`command_succeeded` distinguishes those outcomes.
  Thus a failing test can inform the next coding turn without operator reconciliation.
  Timeout/overflow never becomes an automatic rerun. CLI exits success only for a
  completed exit-0 pair; other paired observations use a fixed non-success status.
- Exec/setup failure after durable `Started`, monitor/pipe/wait/cleanup errors,
  lost observation, host panic, Store commit error, or any run/grant fence is
  conservatively `Unknown`, unpaired, and `needs_attention` (or existing cancelled
  state). Even a known `ENOENT`/exec failure does not downgrade a started invocation
  to replayable `NotStarted`. Raw OS diagnostics never persist.
- A terminal observation arriving after a fence is **evidence only**, without raw
  output disclosure, new pair or wakeup. Preserve monotonic completed-effect
  evidence, including nonzero/timeout observations: it proves execution, not a
  successful test. Share the ledger's existing late-success protection; do not let
  an earlier generic error hide later observed execution or permit contradictory
  `not_started`/failed reconciliation. Account for its existing success-marker
  semantics explicitly in implementation rather than inventing a second ledger.
- Crash before the atomic parking transaction commits (before the Process `Intent`
  exists): no Process invocation is durably parked and no Process spawn is possible.
  Any separately durable `Started` provider invocation follows ordinary provider
  recovery; it is not a Process `NotStarted` result.
- Crash after parking but before durable `Started`, whether the decision is still
  Pending or already Approved: reopen/recover preserves the exact immutable request
  and decision, Process invocation `Intent`, and run/agent `waiting_approval`. It
  neither dispatches nor reclassifies this parked wait as `NotStarted`; only a later
  explicit dispatch of the exact request can compete for the single-winner start.
- Crash after durable `Started`—including before spawn or after exec/exit before
  commit—recovers as `Unknown`, never auto-replayed. `NotStarted` is for a separately
  terminalized/fenced unstarted request (for example explicit denial or a Process
  grant change; explicit cancellation records `Cancelled`), not ordinary parked
  recovery.
- `close-approval-call`, `resolve-effect`, and Retry remain separate owner actions.
  Closure pairs the fixed interrupted error before deferred mail; it does not
  assert process termination or reconcile effects. Reconciliation requires owner
  inspection of any possible orphan/external effects. Retry starts a new provider
  attempt, not a replay of this process; another process needs another exact
  proposal/ID/approval. A completed exact resubmission returns event-free inspection
  status without reopening paths or starting a process.

## 5. Product and runtime surfaces

Owner commands are standalone/offline: close TUI first; the exclusive Store lock
spans review input, but never hold a SQLite transaction while waiting. Same-user
stdin/Store APIs remain trusted local owner interfaces, **not authenticated human
presence**. No new TUI decision framework is required.

```text
process-workspace-grant AGENT_ID
  -> {agent_id, kind:"process", scope:null|string, epoch}
grant-process-workspace AGENT_ID SCOPE --confirm
revoke-process-workspace AGENT_ID --confirm

tui --process-workspace SCOPE --process-policy /absolute/policy.json
review-process APPROVAL_ID
dispatch-process APPROVAL_ID --process-workspace SCOPE --confirm
```

Grant uses `registration::grant_process` (fresh registration reconstruction then
existing Process setter); inspection/revoke are core-only and work with missing
roots. Every mutation advances only the Process epoch. Grant is eligibility, not
network/ambient/output consent. Do not add a diagnostic-only increment or a second
policy registration/grant table. Parser/DB/output errors are fixed safe text,
including invalid UTF-8, malformed option prefixes and optional backtraces. Output
failure after mutation means inspect stored state, never infer no effect.

Product startup order is parse → Store open/migrations → exact equality of all
selected Read/Write/Process opaque workspace IDs → registration and Process policy/
backend validation → provider/model/credential factory → runtime recovery/scheduling
→ root creation/terminal. Require both Process flags or neither. Process-only
selection installs no Read/Write host. Optional Read/Write for the same ID retains
independent grants. No CWD inference or grant mutation. Extend startup via a new
`prepare_with_process` delegating to one shared preparation implementation, keeping
accepted `startup::prepare` source-compatible. Validation performs no process,
recovery, grant/decision mutation or dynamic `.gitignore` scan.

`Runtime::start_with_process_proposals(store, provider, config, read_host_option,
write_proposal_host_option, process_proposal_host)` installs the explicit closed
routes only. It is provider-enabled and retains normal recovery/ready scheduling.
Process definitions are offered only for the agent's exact **current Process**
grant; startup flags/parent/Write grants are insufficient. The scripted provider
never proposes. TUI still cannot approve, dispatch, or execute. Newly parked work
releases its slot; preflight retains its slot/lease through joined observation.

`review-process` loads the exact persisted typed request and original call mapping,
renders escaped executable/argv/cwd/environment/limits plus the unsandboxed/network/
output/orphan warnings. Stale but structurally valid requests may be denied, never
approved; malformed/unsupported typed requests fail before prompt and remain
eligible for core interrupted closure after a fence. Owner input uses bounded
newline-terminated lines (64 bytes each), no CRLF/extra whitespace/EOF approval:
`ack-ambient-authority`, `ack-unrestricted-network`, `ack-provider-output`, then
`approve`. `deny` or `abort` at any prompt selects that action; acknowledgments
alone record nothing. After input recheck mapping/request/run/grant/root/executable
before the exact `approve_parked_approval`; denial uses existing core eligibility.
A persisted Approved decision means the trusted owner accepted all immutable
required terms. This is not authentication against arbitrary native Store callers.

`Runtime::start_process_dispatch(store, config, Arc<dyn ApprovedProcessHost>)`
and `dispatch_approved_process(ApprovalRequest) -> Result<bool>` share the existing
provider-free supervisor and 16-command queue. They do not construct a provider,
read credentials, call recover, enumerate/schedule Ready work, approve, inherit
or mutate grants, auto-dispatch/replay, or schedule the resulting Ready follow-up.
Use the real native host in `dispatch-process`. Check exact historical completed
pair first; pending/denied/wrong kind/scope/mapping/stale or Started/Unknown requests
cannot run. Register SIGINT/SIGTERM before runtime creation. Observe durable state
every 25 ms with CLI observation deadline `timeout_ms + 5_000 ms`; on signal/error/
deadline request stop/fence and **always join** before final inspection/printing.
Join has no forced timeout. Capacity denial remains an explicit nonqueued result.

## 6. Storage and compatibility

**No schema migration is required for this design.** Schema 9 stores Process
kind/epoch and opaque approval bytes already; `approval_calls.result` is text.
Use versioned canonical Process parameters/results and existing decision/correlation
rows. Keep schema-8 intermediate APIs separate; they do not acquire a model route
or a process executor. Existing Write rows, private data, fixed success strings,
recovery/denial/closure semantics and defaults must remain byte-compatible.

Replace only the hardcoded parking SQL kind `'write'` with the validated bound kind;
keep every surrounding authority/budget/correlation check. Result validation and
completion helpers must dispatch on persisted kind, not caller labels. Earlier
Write-only methods reject Process rather than silently expanding their authority.
No old read/write grant is migrated into Process, no existing approval is upgraded
with new consent, no old opaque Process request becomes executable merely because
its kind was already stored. Only strict `native-process-v1` typed requests from
the genuine proposal route can enter the product dispatcher. Prove current schema
reopen plus existing v8→v9 retention/rollback and future-version rejection tests
remain valid; do not add a fake schema bump for a new JSON adapter version.

## 7. Acceptance matrix (required, not performed)

All fixtures use isolated temporary stores/workspaces, env-cleared harmless helper
executables and offline providers. Guard helper modes so ordinary test discovery
cannot execute an effect. No real credentials, user workspace, network downloads,
live provider or public-network test is authorized by this contract. Use barriers
and bounded waits, not sleeps as correctness proofs; concurrently drain test-parent
pipes too. Retry only typed pre-operation Store `WouldBlock`, never an effect.

| Boundary | Required deterministic evidence |
|---|---|
| Parsing/bounds | Strict policy/model/typed payload objects; duplicates/escaped duplicates, arrays, trailing input, NUL, invalid UTF-8 CLI, path/argv/time/serialized limits; metacharacters delivered as literal argv; no fallback shell. |
| Startup/defaults | Neither Process flag by default; missing flag pair, incompatible scopes, missing/replaced root, unsupported policy/host/privilege capability all rejected before provider factory/credential/recovery/root/terminal; Read/Write regressions unchanged. |
| Grant authority | Read/Write/parent grants cannot advertise, preflight, approve or dispatch Process; no child inheritance. Exact current Process grant, same-scope epoch changes, separate run/task/generation and cross-Store tokens/receipts tested independently. |
| Proposal/approval | Genuine runtime proposal to typed host/private park; arbitrary independent IDs; no manual approval fixture substitutes for this end-to-end route. Abort/missing acknowledgments/EOF cause no decision; exact approval remains inert; changed argv/cwd/env/limits/identity/required terms fails; denial pairs before deferred input/child mail. |
| Executable/cwd/FDs | Symlink/non-ELF/special/setuid/capability rejection; root/executable replacement before and after pin barriers; actual exec uses pinned inode and cwd fd. Child sees exact env and no provider/Store/socket/unrelated non-CLOEXEC fd. A deterministic valid-header foreign-architecture ELF fixture passes ELF preflight and is verified to return `ENOEXEC` from direct exec on the test kernel; arrange its payload so a `/bin/sh` fallback would create a unique sentinel. After durable `Started`, assert the fixed `Unknown`/unpaired outcome and no fallback shell (sentinel absent). Test mode prints fixture markers only, not actual environment secrets. |
| Normal build/test | Harmless parent helper launches cooperating child; both pipes concurrently exceed a pipe buffer without deadlock; zero and nonzero exit, signal, UTF-8 split/invalid bytes/control bytes, head/tail/counts/omissions and large exact provider pair after reopen. A tiny isolated local Cargo fixture with build.rs and child/test execution validates intended composition, using `--offline --locked` and prepared toolchain/cache only. |
| Resource stops | Deadline, CPU signal, 1-MiB output overflow from either/both pipes, TERM ignored then KILL, inherited pipe writer, leader-exits-before-child; bounded memory and drain, direct child reaped, no group signal after leader reap. No claim to reap arbitrary non-child descendants or contain deliberate escape. |
| Failure paths | Exec failure after Started, pipe/read/wait/setup error, worker panic, Store liveness/commit error, output-write failure; fixed safe diagnostics with backtraces enabled; Unknown/unpaired versus completed typed nonzero/timeout/limit distinctions. No raw OS errors in durable events or public output. |
| Active fencing | Cancel, Process revoke, same-scope regrant, shutdown and Drop barriers before spawn/during pipes/after exit-before-commit; prompt stop request, late-output discard, monotonic completion evidence, no new pair/wakeup after fence. Read/Write mutation alone does not replace Process fencing. |
| Capacity/lease | Block reap/cleanup deterministically; independent async/Store work progresses, active root/child/per-parent capacity and same-Store supervisor lease remain held, another process cannot open DB, no automatic queued replay; explicit new submission only after joined release. Dispatch-only runtime observes revoke without a provider scheduling tick. |
| Crash/restart | Real subprocess SIGKILL at separate barriers: before the atomic parking/Process-Intent commit; after parking while Pending; after approval but before dispatch; after durable Started but before spawn; after an exec marker; after exit before commit; and after result commit before CLI output. Reopen/recover proves no Process intent before parking; Pending/Approved parks retain the exact request, decision, `Intent`, and `waiting_approval` and remain inert. An explicit exact dispatch after recovery can win once; a competing/repeated dispatch loses. Durable Started (including pre-spawn) recovers Unknown; committed observations/pairs remain committed. No auto-spawn/replay. |
| Owner recovery | Pending/Approved parked requests reopen/recover unchanged as `Intent` + `waiting_approval`, preserving the exact request and decision; neither auto-dispatches, and an explicit later dispatch of that exact request remains the single winner. Explicit denial or a separate fence terminalizes unstarted work (`NotStarted`, or `Cancelled` for cancellation); Unknown refuses dispatch. Completed exact resubmit is event-free without path reopening; interrupted closure and reconciliation in both orders, contradictory resolution after late execution denied, and separate Retry never replays the old process. Test supervisor SIGKILL can leave a harmless orphan: test parent cleans it using its own live fixture ownership, never a product persisted PID. |
| Privacy/follow-up | Private env/policy/root/identity/terms excluded from events/FTS/provider projection; original argv retained as context; authorized bounded stdout/stderr appears only in the exact untrusted result pair/FTS, not raw progress/log/error. Provider-free dispatch leaves unrelated Ready/Running/provider records unchanged and successful follow-up unscheduled; later explicit provider start receives the exact result before deferred mail. |
| Platform/MSRV | Linux capabilities exercised; macOS fail-closed compile/conditional tests when available, never Linux-as-parity. Rust 1.96.1 workspace fmt/strict Clippy/test/build/PTY and independent Rust 1.89.0 core tests; dependency/lockfile changes reviewed. |

Crash tests need real internal spawn/exit/commit barriers, not only a wrapper before
host entry. Keep hooks private/test-only, production APIs unaffected. No process
crash test may leak an unmanaged fixture child. Parent independently observes
focused repeated suites and full validation; then obtains fresh independent
adversarial integration review before product acceptance. None is claimed here.

## 8. Cohesive implementation plan and ownership

Use **one or two implementation increments**, not another long chain of diagnostic,
trait-only, library-only and unactivated checkpoints:

1. **Library vertical plus offline acceptance:** make the small shared core
   generalization; implement strict native process policy/preflight/revalidation,
   supervised executor and typed exact-result path together. Include mock core
   races and real harmless helper/Cargo/process crash tests. Keep product Process
   off until review accepts the integrated lifecycle, privacy and drain behavior.
2. **Product vertical:** owner Process grant/review/dispatch commands, explicit
   startup/TUI proposal wiring, provider loopback follow-up and real CLI/restart/
   signal/PTY fixtures; refresh user/API/security/status/ticket/roadmap docs and
   perform independent integration acceptance. Can merge with (1) if ownership and
   review remain bounded; do not ship a half-connected executor as full DMI-010.

Suggested disjoint file ownership (core public type signatures agreed first):

| Owner | Files and key changes |
|---|---|
| Core implementer | `crates/demi-core/src/store/approval_calls.rs` shared token/kind-aware parking/typed completion; `store/approval.rs` only necessary kind checks; `runtime.rs` closed proposal/effect routes, stop/fence/drain; new `crates/demi-core/src/process.rs` host-neutral result/stop types and bounds; `provider.rs` exact Process large-pair validation; `lib.rs` exports; core tests. No separate ledger/schema. |
| Native adapter implementer | New `crates/demi-workspace/src/process.rs`, `process/model.rs`, `process/linux.rs` and private process test modules; `lib.rs` module export; `registration.rs::grant_process`; `startup.rs::prepare_with_process`; adapter Cargo manifest as needed. Typed policy/request/review/identities stay here. Existing file writer remains unchanged except genuinely shared helpers. |
| Product implementer | New `crates/demi-cli/src/process_grants.rs`, `process_review.rs`, `process_dispatch.rs`; `main.rs` safe parser/commands/startup; existing lifecycle helper may be shared only without changing Write behavior; CLI subprocess suites/PTY smoke. Avoid duplicated polling/drain orchestration if a small private helper suffices; no UI framework. |
| Coordinator/docs | Accept this contract first; serialize changes to shared manifests/lockfile/API exports and documentation. Later update `STATUS.md`, `docs/ROADMAP.md`, ticket, `docs/BOOTSTRAP-CONTRACT.md`, `docs/SECURITY.md`, architecture/README to match implemented evidence and explicit limitations. No parallel jj history mutation. |

Reuse the existing pinned Rustix version for process/event/resource primitives
(enable needed Linux adapter features) and the already locked libc version for
the missing close-range primitive. Std process spawning plus a joined worker is
sufficient, without a new runtime framework. No OS process dependency enters
`demi-core`, no Wasmtime/Rig/TUI dependency enters the kernel. Re-evaluate only if a
required primitive cannot implement the reviewed ownership/identity contract;
fail closed rather than silently weakening it. This document chooses conservative
usable defaults; there is no unresolved user-policy question blocking coordinator
review. Acceptance of the design is not implementation, tests, security audit,
macOS support, or MVP completion.
