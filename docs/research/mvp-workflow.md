# DMI-015 offline coding workflow — accepted automated gate; manual gate pending

**Superseded gate, preserved evidence.** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md) rebaselines DMI-015 to validate the new conversation-first workflow after DMI-031–042. The old offline suite remains accepted historical/current-legacy evidence, not acceptance of that redesign or full MVP. **Next: redesign implementation and deterministic offline fixtures, not key configuration or the old manual smoke.** The dated provider authorization/missing-key record below is historical and held; this documentation cleanup grants no fresh live-provider, credential or real-workspace authorization.

This handoff records the original offline automated gate, implemented alongside the bounded Linux DMI-010 Process product path. Its fixtures use deterministic in-process providers, not live models. Native grants, exact approvals/dispatch, whole-child foreground waits, explicit resources and manual summaries below describe the legacy workflow, not target prerequisites. Preserve durable identity, provenance, ordering, known observations and no blind replay in the replacement.

## Accepted offline scope and boundaries

The new test-only files are:

- [`crates/demi-cli/tests/mvp_workflow.rs`](../../crates/demi-cli/tests/mvp_workflow.rs) — five active integration tests and one ignored copied-ELF helper entry point.
- [`crates/demi-cli/tests/support/mvp_workflow.rs`](../../crates/demi-cli/tests/support/mvp_workflow.rs) — disposable repository/DB fixture, deterministic provider, actual CLI helpers, privacy assertions, and state/reopen helpers.

The suite deliberately reuses the accepted Process product path's test-private [`owner_cli.rs`](../../crates/demi-cli/tests/support/owner_cli.rs) helper for definite Store-lock retry, bounded concurrent pipe drains, and child kill/wait. It adds no public APIs, production fault hooks, subprocess/crash framework, or per-agent subprocess loop. Durable agents remain records and in-process tasks. Subprocesses in these tests are whole-application owner CLI invocations and an explicitly approved copied native ELF, **not agent processes**.

The offline vertical composes actual Client commands, typed coding batches and model-directed controls, native read tools, the real Write and Process proposal/review/dispatch CLI routes, resource application, explicit context compaction, SQLite reopen/recovery, and a real guarded native ELF execution. Provider outputs are deterministic fixtures, not model-generated. The actual interactive TUI Process route is tested separately by the accepted Process product path's PTY smoke with the scripted provider; this MVP fixture does not inject its provider into the TUI.

## Automated scenarios

Five active tests cover these cases:

1. **Inspect → delegation → edit → approval → test → report.** A typed coding batch parks the root before root provider work and creates one genuine child. The fixture grants that child Read separately (no grant inheritance), then uses actual `read_file`, `list_files`, and `search` results. The awaited child task/attempt result wakes the root once. The root uses the real Write proposal host; the exact request is privately reviewed/approved and remains inert through Store close/reopen/recovery. The actual `dispatch-file-edit` CLI changes only the guarded target. A separate explicit Process grant and later provider turn produce a genuine `run_process` proposal; the actual `review-process` CLI accepts the exact three acknowledgment lines and approve, and the actual provider-free `dispatch-process` CLI executes a copied guarded ELF. The helper checks the edited fixture and exact environment and writes a one-shot receipt outside the registered repository. The test validates the real process-result envelope, zero exit, exact assistant-call/result pair before deferred owner/child mail, private-data exclusion, and exactly one later explicit provider follow-up. Re-dispatch does not repeat the helper.
2. **Controls, exact await, and input across reopen.** Actual model-directed `spawn_agent`, `message_agent`, `await_agent`, and `request_input` calls travel through Runtime. The parent waits for the selected child task/attempt; recursive child spawning is denied. Waiting input survives Store close/reopen/recovery; steering does not answer it, while explicit owner input resolves the exact pair before queued steering. No notification echo loop or agent subprocess is used.
3. **Bounded owner fan-out.** An explicit batch above the configured bound is rejected without partial children; an in-bound batch creates exactly the requested children. The parent wakes only after the awaited batch completes, and duplicate child completion cannot duplicate delivery.
4. **Controls during a delayed provider call.** A barrier proves the provider call entered. The owner can inspect another agent, steer, and cancel during the wait; joined shutdown cannot persist the late provider/result pair, wake or echo the agent, or index late output. The started provider effect remains Unknown.
5. **Selected resource and explicit summary.** An unselected resource is absent from provider context. Actual `resources apply` sends only the selected resource as provenance-bearing untrusted User input to the selected agent; children do not inherit it. A caller-authored summary is explicitly selected, survives Store reopen, and is projected as untrusted Summary context; no automatic summarizer is introduced.

The test-only helper is ignored in ordinary test discovery and checks its private cwd/fixture guard before effects. The test tree, DB, copied ELF, sentinels, policy files, and output are isolated under disposable temporary directories. Tests and logs contain no actual credentials or live-provider responses. Treat private review output and raw test artifacts as local-only; do not copy sensitive real request material into fixtures or publish unreviewed logs.

## Focused reproduction and worker evidence

On Linux with the project Rust 1.96.1 toolchain, run the focused suite offline:

```sh
CARGO_BUILD_JOBS=2 \
CARGO_PROFILE_DEV_DEBUG=0 \
CARGO_PROFILE_TEST_DEBUG=0 \
CARGO_INCREMENTAL=0 \
CARGO_NET_OFFLINE=true \
cargo +1.96.1 test -p demi-cli --test mvp_workflow --locked
```

The worker observed **5 active tests / 1 ignored** passing, strict focused Clippy, focused rustfmt, and 20 default-parallel repetitions of the compiled focused test binary (**100 active checks**, plus 20 ignored-helper listings). The accepted native SIGKILL/recovery complement was rerun once. Logs: `/tmp/demi-mvp015-offline-final.log`, `/tmp/demi-mvp015-offline-repeats.log`, `/tmp/demi-mvp015-offline-clippy.log`, `/tmp/demi-mvp015-offline-fmt.log`, `/tmp/demi-mvp015-offline-crash-complement.log`. These are worker-focused observations, not the parent full-workspace gate.

The Process product worker separately reported **523 workspace tests passed / 17 ignored**, 228 core MSRV tests, and 20 repetitions each of three CLI suites (**60 suite runs / 1,460 executed checks**); the combined root includes this five-test workflow and one ignored helper. The worker repetitions remain separately scoped worker evidence. Final parent validation of the integrated root passed Rust 1.96.1 fmt, strict workspace Clippy, 523 locked workspace tests (17 ignored), locked build, real Unix PTY smoke, and Rust 1.89.0 `demi-core` tests (228). Fresh independent Sol xhigh review against `d6608e92` returned exact CLEAN in round 2 after one test-only review-fix round; the low-severity portability finding and unchanged extraction into `process_cli.rs` are detailed in the [Process product evidence](process-product.md#review-and-acceptance-evidence). Parent also passed 20 repetitions of each of nine focused suites (180 nonempty runs / 2,720 checks); see the [full breakdown](../../STATUS.md#process-product-and-offline-mvp-acceptance). The parent validation record is `/tmp/demi-process-product-parent-validation.json`. See the [accepted Process product handoff](process-product.md) and [current project gate](../../STATUS.md#process-product-and-offline-mvp-acceptance).

## Limits that remain open

This accepted test suite does **not** prove live model behavior, provider interoperability beyond existing adapter fixtures, user authorization/presence, sandboxing, macOS support, or complete MVP acceptance. It does not fill the accepted native Process implementation's documented gaps: no positive shell-fallback sentinel witness, no real disk commit fault in place of the injected Store monitor fault, no new read/wait/fd-capability-denial test, no escaped process-group test, and no complete native capacity matrix. Other crash/recovery and native fault coverage remains in the separately scoped accepted suites; this offline gate does not reimplement or silently broaden those claims.

<a id="manual-gate--bounded-authorization-execution-blocked"></a>

## Historical manual gate — held, not the next action

The old manual gate was never run and is now held under ADR-0005. The record below preserves what was authorized and observed at that checkpoint; it is not an instruction to resume, inspect credentials, configure a key or call a provider. DMI-015 remains In progress for the redesigned workflow.

### Current authorization and blocker — 2026-10-18

**Historical record (held by ADR-0005):** the owner authorized the official OpenAI `gpt-4.1-mini` provider for a fresh disposable repository, using `OPENAI_API_KEY`, with a maximum of **12 billable provider turns**. This covers only that provider/model, network/billing exposure, and disposable fixture. It does not authorize exact edit approval/dispatch, Process policy selection, the three Process acknowledgments/review, or Process dispatch. The parent checked only the boolean presence of `OPENAI_API_KEY`; it was not configured in the agent-launch environment. No key value was read, printed, or stored. No live provider call or manual-gate test was started; this gate has **0 provider turns and 0 effects**.

**Superseded next action:** the former instruction was to configure the missing launch-environment key privately, then resume within the bounded authorization and separate exact-edit/Process approvals. **Do not follow it as the current handoff.** No provider turn or manual effect occurred; no key value was read, printed or stored.

**Current next action:** implement the ADR-0005 redesign and its offline disposable-fixture gates, then validate rebaselined DMI-015 before MVP/Self-host promotion. The new vertical must prove a foreground conversation available during worker tasks, inherited native authority/role restrictions, ordinary file/shell work, automatic/lazy resources and compaction, paused reopen and explicit linked retry without blind replay. Future live/manual validation requires an explicit decision at that gate; this cleanup supplies none. Preserve sanitized evidence and never put credentials, raw environment or sensitive user content in documentation.
