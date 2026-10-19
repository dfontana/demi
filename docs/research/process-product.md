# DMI-010 Process product — accepted bounded Linux scope

**Legacy product reference.** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md) replaces this native permission/UX direction, not the shipped behavior or bounded acceptance evidence below. The default-off flags, independent per-agent grants, three acknowledgments, private review, explicit dispatch and manual repair remain current until replaced. Target ordinary native file/shell authority is inherited by workers without that choreography, independently of the read/status-only emissary palette; guest/RPC/extension/MCP boundaries remain unchanged. Target shell accepts Unix text, optional seconds/no omitted deadline, full launch environment, uncapped temporary full output and durable bounded excerpts/outcomes. It is unsandboxed and cancellation is not rollback. Reopen paused; preserve known observations, ordering and uncertainty, with harness-owned bookkeeping and new linked explicit user retry, never blind replay. DMI-031, DMI-040, and DMI-041 are accepted only within bounded component scopes. DMI-032/033 model routing and limit controls are implemented, but their final round-3 report-only review remains CHANGES_REQUIRED with two findings after two fix rounds. DMI-035/036 remain unaccepted after a final CHANGES_REQUIRED adapter report with three unresolved findings. DMI-040 lazy text-resource discovery/editor integration is Done within its scope; resource discovery fails closed on macOS, with no macOS run or parity claim. The old missing-key smoke is historical and not next; no live/credential authorization is added. See the [current review/validation handoff](../../STATUS.md#current-unresolved-reviews-and-parent-validation-2026-10-19).

This handoff describes the accepted default-off Linux CLI/TUI Process product path on top of the separately accepted trusted-library implementation. DMI-010 is Done within this bounded Linux contract; this does not claim macOS parity, authenticated human identity, a sandbox, or closure of the accepted native implementation's remaining fault-matrix gaps. The original [Process execution contract](process-execution.md) remains the legacy implementation reference, not the ADR-0005 target. Product activation remains explicit and every exact request still requires the stated owner acknowledgments and explicit dispatch. The accepted library boundary, its validation, and its remaining native fault-matrix gaps are in the [implementation handoff](process-implementation.md#accepted-process-library-implementation-2026-10-18).

## Default-off product path and startup ordering

The default scripted TUI, demo, and TUI without explicit Process selection do not advertise Process. Selecting a saved Process grant does not enable the tool. The TUI requires both an explicit registered scope and an explicit policy file:

```sh
cargo run --locked -- --db .demi/context.sqlite tui \
  --provider openai --model MODEL \
  --process-workspace SCOPE \
  --process-policy /absolute/path/process-policy.json
```

OpenAI is a separate network/billing choice; automated tests use deterministic provider fixtures, not a live model. The scripted provider does not propose `run_process`. Process-only selection installs no Read or Write route. Optional `--read-workspace` and `--write-workspace` selections are accepted only when their opaque scope IDs are byte-identical to `--process-workspace`. Distinct IDs for the same physical root are rejected.

Startup compares all selected Read/Write/Process scope IDs **before loading the policy file**, before provider/model/credential construction, runtime recovery/scheduling, frontend root creation, or terminal entry. The full sequence is argument parsing → Store open/migrations → required Process flag-pair and opaque-ID compatibility checks → strict policy-file load → saved registration reconstruction and policy/root/executable validation → provider/model/credential construction → runtime recovery/scheduling → frontend root/terminal. Missing or invalid configuration, replaced registrations, and unsupported platform capabilities fail closed before the later stages. This is product startup ordering, not a guarantee that ordinary Store open/migrations are read-only.

The owner-selected JSON object is strict (unknown fields rejected, maximum 16 KiB) and uses these exact fields and fixed policy strings:

```json
{
  "version": 1,
  "executables": ["/absolute/allowlisted/program"],
  "path": ["/absolute/tool/directory"],
  "home": "/absolute/private/home",
  "cargo_home": "/absolute/private/cargo-home",
  "tmpdir": "/absolute/private/tmp",
  "authority": "same-user-unconfined",
  "network": "ambient-unrestricted",
  "output": "provider-context"
}
```

`executables` and `path` each contain 1–8 entries; executable paths are unique, absolute, normalized paths (up to 128 bytes), and PATH entries are absolute normalized directories (up to 1024 bytes, without `:`). HOME/CARGO_HOME/TMPDIR are absolute normalized paths up to 1024 bytes. The Linux host validates the registered root and pins an explicitly allowlisted ELF. These paths and values describe configuration; they do **not** sandbox or restrict the authority of the process. The policy is explicitly selected, not discovered from the repository or ambient environment.

## Independent Process eligibility grant

Close the TUI and other Store owners before using the offline grant commands; the database lock is exclusive for the command lifetime. Register a workspace using the existing [legacy workspace configuration workflow](../LEGACY-CLI.md#workspace-configuration-and-explicit-tui-read-opt-in), then use the returned opaque scope:

```sh
cargo run --locked -- --db .demi/context.sqlite process-workspace-grant AGENT_ID
cargo run --locked -- --db .demi/context.sqlite grant-process-workspace AGENT_ID SCOPE --confirm
cargo run --locked -- --db .demi/context.sqlite process-workspace-grant AGENT_ID
cargo run --locked -- --db .demi/context.sqlite revoke-process-workspace AGENT_ID --confirm
```

Inspection emits `{agent_id, kind:"process", scope, epoch}` as JSON and does not create a missing grant row. Granting reconstructs and validates the saved registration; revoking is core-only and remains available if the root is missing. Each grant/revoke advances only the Process epoch. Read, Write, and Process are independent; grants do not inherit to children. This grant establishes **proposal eligibility only**, not owner consent, approval, runtime enablement, or dispatch. Same-user Store/CLI APIs are trusted local interfaces, not authenticated user identity or physical-presence proof.

The Process proposal definition is offered only when the TUI explicitly selects the scope and that agent's current Process grant exactly matches it. The real TUI runtime installs only proposal handling, never a Process executor or approval action. A genuine proposal is durably parked at `waiting_approval` with the unsafe invocation still `Intent`. The TUI cannot approve, execute, or dispatch it. This product increment changes only the CLI/TUI layer and test/smoke fixtures: the accepted native constructor/library contract remains stable, with no public core API, dependency, or application-schema change. Write's existing status/review path remains intact; Process and Write share a small private closed-kind orchestration/pairing helper rather than a new general framework.

## Private exact-request owner review

Close the TUI, then identify the exact approval/unsafe-invocation ID in `effects --agent AGENT_ID`. Do not use the separate provider-invocation or provider-call ID. Review with the same database:

```sh
cargo run --locked -- --db .demi/context.sqlite effects --agent AGENT_ID --after 0 --limit 100
cargo run --locked -- --db .demi/context.sqlite review-process APPROVAL_ID
```

The command prints the complete canonical request—executable, literal argv, all environment entries, policy/root metadata, pinned executable identity, limits, and required terms—as visible ASCII escapes, up to 128 KiB. It is sensitive, unredacted owner material: use private stdout only; do not redirect it to logs, files, providers, or shared terminals. The command holds exclusive Store ownership while waiting for input but holds no SQLite transaction. Same-user stdin is trusted, not authenticated presence.

To approve, enter exactly these four separate LF-terminated lines, each at most 64 bytes:

```text
ack-ambient-authority
ack-unrestricted-network
ack-provider-output
approve
```

At every step `deny` or `abort` is also accepted; EOF aborts. Whitespace, CRLF, extra bytes, missing newline, or any other input records no approval. Before prompting, the command attempts fresh mapping/registration/policy/executable validation; after all input, approval revalidates the exact original proposal and then asks the core to recheck the exact parked request and live run/Process-grant state. A stale request can be denied when the core still permits denial, but cannot be approved. Malformed/unsupported typed requests fail before prompting. Approval records the owner decision but leaves the effect at `Intent` and the agent at `waiting_approval`; it does not execute or schedule anything. The full review flow and limits are captured in the actual implementation and tests; no general approval framework was added.

## Provider-free explicit dispatch and result meaning

After approval, close the review process and explicitly dispatch the exact approval ID and selected scope:

```sh
cargo run --locked -- --db .demi/context.sqlite dispatch-process APPROVAL_ID \
  --process-workspace SCOPE --confirm
```

The CLI validates the exact approved request and fresh executable/root mapping before a new durable start. It then uses the provider-free Process runtime: no provider construction/key access, recovery, unrelated Ready-agent scheduling, or automatic follow-up. The lifecycle polls durable state every 25 ms and observes a deadline of the request timeout plus 5 seconds. SIGINT/SIGTERM or deadline fences the active work, then the runtime is joined before the final state and exact original provider-response/result pair are checked. Every post-runtime-creation path—including admission failure and Store-observation errors—joins; there is **no join timeout**, so cleanup can block indefinitely on non-cooperative or uninterruptible work. Success is reported only after join and proof of the exact original pair. The completed agent may become Ready, but no provider turn runs until a separate explicit provider-enabled start; deferred input remains ordered after the pair.

- Exit zero means an observed zero exit was joined and its exact result was paired. The command does not start a provider or claim a later model report.
- A completely observed nonzero exit, signal, timeout, or output limit has a known observation and exact result pair, but the CLI exits nonzero with `process observed non-success termination; exact result paired; no automatic retry or follow-up`. This is **not** `Unknown`, rollback, or permission to repeat the process.
- `Started`, `Unknown`, malformed/mismatched pairs, and other ambiguous cases are never replayed. The fixed error directs the owner to inspect persisted effects. A failed final stdout write can follow a committed effect: inspect persisted state rather than trying the operation again.
- Exact completed resubmission checks the saved pair before reopening obsolete root/executable paths, is event-free, and never runs the effect again.
- Admission/capacity failure leaves no queued replay. A later submission must be a new explicit owner action after inspection.

The executor uses literal argv and a fixed nine-variable environment, with null stdin and bounded captures/deadline. Output is untrusted and is persisted/searchable as ordinary conversation; it may reach a later provider turn. Exact provider/call/result pairing is required. These bounds are not a sandbox.

## Security and platform limits

**UNSANDBOXED:** cwd is only an initial directory. The process and its children retain ambient same-user filesystem and unrestricted network authority outside it. Allowlisted executable paths, fixed environment, configured HOME/cache/tmp paths, offline flags, and `no_new_privs` do not isolate credentials, the repository, local services, or other same-user files. Build scripts and tests are executable repository code. Output can be sensitive and provider-visible on a later, separately started turn. Process-group escape, orphaning after supervisor crash, and indefinitely blocking joined cleanup remain possible. The CLI review is not authenticated user presence. Write approval and Read/Write grants do not imply any Process consent.

Linux only. macOS Process policy/reconstruction/execution fails closed; no macOS parity is claimed. Windows is out of scope.

## Tests and acceptance evidence

The accepted product test boundary includes:

- `crates/demi-cli/tests/process_product.rs`: **12 active Linux CLI integration tests and six ignored Linux-only copied-ELF helper entry points**. Real env-cleared CLI subprocesses and isolated temporary stores cover independent grants/epochs/no inheritance, exact four-step review, stale revalidation, exact result pairing, zero/nonzero/signal/timeout/output-limit, capacity denial, post-commit output failure, joined SIGTERM child cleanup/reap, unrelated Ready/Running/Started provider-state preservation, and explicit later follow-up.
- [`crates/demi-cli/tests/process_cli.rs`](../../crates/demi-cli/tests/process_cli.rs): **one active portable Linux/macOS CLI integration test**. It covers parser/UTF-8/error privacy with the real CLI, Unix `OsStr` invalid-UTF-8 arguments, and corrupt-database failure; it uses no native Process/backend fixture.
- `crates/demi-cli/src/process_host_tests.rs`: actual TUI startup preparation/runtime composition with default-off behavior, exact-current-grant offers, proposal-only inert parking, and scope/policy ordering.
- `crates/demi-cli/src/process_dispatch_tests.rs`: eight deterministic orchestration cases for healthy completion, pre-signal, signal/deadline, admission races/errors/capacity, Store polling/final reads, retained lease, join, and late evidence.
- `scripts/smoke_tui.py`: actual Unix PTY Process-only and same-scope combined selection using the scripted provider; rejection occurs before alternate-screen entry and terminal state is restored.

Both CLI suites reuse the test-private shared owner-CLI subprocess helper extracted from the existing Write handoff; this adds no general subprocess framework. The integration suite uses a copied, guarded ELF test executable with actual CLI invocations and isolated temporary databases/workspaces. These are not live-provider tests and do not establish containment or fill all lower-level native gaps. `process_cli.rs` has one active portable parser/error test that runs on Linux/macOS; it does not establish macOS Process execution or parity.

## Review and acceptance evidence

Fresh independent Sol xhigh review of the integrated code, tests, and documentation against base `d6608e92` returned exact **CLEAN in round 2**: two completed reviews / one review-fix round. Round 1's sole finding was a low-severity test-portability issue: Linux-only gating hid portable Process CLI parser/error tests. Those tests were extracted unchanged into the new `crates/demi-cli/tests/process_cli.rs`, which is portable across Linux/macOS. There was no production defect and no production-code fix. No quota-blocked attempt is counted as a review. The selector could not identify a higher-ranked reviewer; the current model was reused in a fresh isolated Sol xhigh review context. The consumed round-2 report is `/tmp/demi-process-product-review-round2.md`.

After the fix, parent validation passed:

| Check | Result |
|---|---|
| Rust 1.96.1 `cargo fmt --all -- --check` | Pass |
| Rust 1.96.1 strict locked workspace Clippy | Pass |
| Rust 1.96.1 locked workspace tests | **523 passed / 17 ignored** |
| Rust 1.96.1 locked workspace build | Pass |
| Real Unix PTY smoke | Pass |
| Rust 1.89.0 locked `demi-core` tests | **228 passed** |

Parent then ran each focused suite 20 times with default parallelism:

| Suite | Tests per run | Runs | Checks |
|---|---:|---:|---:|
| CLI unit | 44 | 20 | 880 |
| Linux Process product | 12 | 20 | 240 |
| Portable Process CLI | 1 | 20 | 20 |
| Existing Write handoff | 16 | 20 | 320 |
| Offline MVP workflow | 5 | 20 | 100 |
| Core Process | 39 | 20 | 780 |
| Native Process (`process::`) | 15 | 20 | 300 |
| Native Write | 3 | 20 | 60 |
| Explicit offline Cargo | 1 | 20 | 20 |
| **Total** | — | **180** | **2,720** |

All 180 nonempty suite runs and 2,720 checks passed. These final parent repetitions are summarized in `/tmp/demi-process-product-parent-repeats-summary.json`; detailed check records are in the parent validation artifacts linked from [STATUS](../../STATUS.md#process-product-and-offline-mvp-acceptance). No macOS compile or run occurred (the available host/target was Linux only), and no credentials, live provider, external network, user workspace/database, or standalone spike execution was used.

The accepted native handoff's evidence gaps remain: no positive shell-fallback sentinel witness, the Store monitor-fault fixture is not an actual disk-commit fault, and no new real read/wait/fd-capability-denial/escaped-group/native-capacity matrix was supplied by this product increment. Do not claim those gaps closed. DMI-015's offline workflow gate is accepted. Its former manual gate's bounded authorization and missing-key blocker are historical and held; no live call or manual-gate test ran. The [preserved authorization/blocker record](mvp-workflow.md#current-authorization-and-blocker--2026-10-18) is not a key-remediation next action: ADR-0005 redesign implementation/offline fixtures come next. Full test/review details, worker-vs-parent evidence, and the current gate are recorded in [STATUS](../../STATUS.md#process-product-and-offline-mvp-acceptance).
