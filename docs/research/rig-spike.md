# DMI-005 Rig low-level provider spike

**Retired source and CI lane — 2026-10-18.** The completed experiment is superseded by the production `demi-provider` adapter and its deterministic loopback fixtures. `spikes/rig/` and its separate lockfile/build artifacts have been removed; this document preserves historical findings, commands and validation, not runnable current instructions. See [provider integration](provider-adapter.md), [production fixtures](../../crates/demi-provider/tests/support/tests.rs), [ADR-0004](../decisions/0004-dependency-reuse-and-rig-gate.md), and [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md). The independent Wasmtime proof is retained because no production component host supersedes it yet.

## Recommendation

**Adopt the low-level Rig API as the DMI-006 candidate, behind a Demi-owned adapter, not its agent runner.** `rig-core` 0.44.0 passes the exercised streaming, tool identity/result, structured-error, cancellation, and no-hidden-loop checks. Reimplementing its wire parsing solely to keep a future adapter at the *current core* Rust 1.89 MSRV would sacrifice maintainable reuse without removing the future Wasmtime application's Rust >=1.96 requirement. Rig requires Rust 1.95; the standalone spike honestly declares 1.95, while the **future application/provider adapter must declare a minimum Rust 1.96** if built with the planned Wasmtime integration. The existing kernel/workspace MSRV remains 1.89. This spike adds no production dependency and does not authorize a silent MSRV bump.

DMI-006 should pin/test integration, decide adapter build layout and toolchain explicitly, audit transport/footprint, and keep Rig types outside Demi's host-neutral contract. If that integration fails a required boundary, choose a direct adapter for the concrete failure rather than a speculative MSRV objection. The narrow direct-wire alternative remains available; it would still need a separately selected and audited HTTP client.

## Production supersession check — 2026-10-18

The retained [production fixture suite](../../crates/demi-provider/tests/support/tests.rs) covers the adoption gate, with the same pinned Rig version:

- `fragmented_interleaved_calls_usage_and_stable_result_identity_no_loop`: fragmented text/arguments, usage, stable IDs, tool-result wire replay and no automatic tool loop.
- `error_truncation_and_http_body_secret_are_not_exposed_or_retried`: structured HTTP/SSE/truncation outcomes, sanitization and observed no-retry behavior.
- `deadline_and_task_abort_close_http_stream_without_retry`: deadline/task cancellation, verified client disconnect and no hidden retry.
- `production_path_intent_before_request_atomic_result_reopen_and_attention` and `rig_loopback_two_round_control_result_identity_without_adapter_effects`: actual durable intent/result/control integration rather than the spike's in-memory journal.

This comparison justifies deleting the redundant standalone source/lockfile/CI lane, not claiming every assertion is byte-for-byte duplicated (the spike's test-harness negative control remains historical evidence). Production tests use synthetic loopback responses, not live compatibility proof. The planning-pass validation is recorded in [STATUS](../../STATUS.md#redesign-planning-and-cleanup--2026-10-18).

## Candidate and exact setup

- `rig-core = 0.44.0` (exact pin), reported as the current crates.io candidate by `cargo search rig-core --limit 5` during the evaluation.
- API exercised: `OpenAIConfig::new(...).with_base_url(...).connect(ReqwestClient::from(reqwest::Client::builder().no_proxy().build()?)).chat("demi-local-mock").stream(CompletionRequest)`, `Streamed<Completion>` / `CompletionStream`, `StreamEvent`, `finish`, `ToolCall::result`, and OpenAI chat history replay.
- Provider shape: OpenAI Chat Completions-compatible HTTP/SSE served by an in-process mock bound only to `127.0.0.1`; the explicit Reqwest client disables environment proxies (`no_proxy()`). The request model is synthetic. The configured token is a synthetic string, not a credential; the mock does not record or print request headers. There are **no real provider requests, credentials, or model calls**.
- `spikes/rig/Cargo.toml` defines an independent Cargo workspace and `spikes/rig/Cargo.lock` pins its complete resolution. Rig defaults are disabled; the spike uses a direct `rig-reqwest` dependency with Rustls for the HTTP client path, configured with Reqwest's `no_proxy()`. Build debug info is disabled and incremental compilation is off.

## Sanitized evidence

Historical reproduction commands (source retired; do not run from the current checkout):

```sh
CARGO_TARGET_DIR=/tmp/demi-rig-target cargo run --manifest-path spikes/rig/Cargo.toml --locked
CARGO_TARGET_DIR=/tmp/demi-rig-target cargo test --manifest-path spikes/rig/Cargo.toml --locked --all-targets
```

The executable printed:

```text
streamed text fragments=2, tool-argument fragments=2, stable call id=call_local_7, usage=13/9/22; tool result preserved under same id; explicit requests=2; stub journal=["intent:1", "network-request:1", "commit:1", "intent:2", "network-request:2", "commit:2"]
```

The mock accepts connections after the scripted replies too, so a follow-up or retry attempt remains countable instead of failing against a server that has already exited.

| Case | Observed result |
|---|---|
| Fragmented text and tool arguments | Typed partial text events (`partial `, `text`), a typed tool-call start, then argument fragments (`{"query":`, `"42"}`). The folded call has function `lookup` and JSON arguments `{"query":"42"}`. |
| Identity and tool-result conversion | The provider's `call_local_7` survives folding. `ToolCall::result` carries that identity into the next `UserContent::ToolResult`, and the next serialized request uses `role: tool`, `tool_call_id: call_local_7`, and the result text. |
| Usage / response metadata | Stream reports input 13, output 9, total 22 and response ID `mock-response-1`. Request body asks for streaming at `/v1/chat/completions`. |
| HTTP error | Forced HTTP 503 is a `ProviderResponse` with status 503, JSON error code `mock_overloaded`, and response header request ID `mock-http-request-503`; `finish()` retains the structured error. Exactly one request was accepted during the quiet observation window. |
| In-band stream error | Forced 200 SSE error envelope remains a structured `ProviderResponse` with JSON code `mock_stream_failure`, including at `finish()`. Exactly one request was accepted. |
| Truncated stream | 2xx SSE ending without a finish or `[DONE]` produces `ProviderError::Truncated`, including at `finish()`; exactly one request was accepted. |
| Cancellation | The caller reads a partial text item then drops the stream. The mock observes the HTTP client close the still-open response (not merely a dropped observation channel). Exactly one request was accepted. |
| Deadline | A caller-owned 50 ms `tokio::time::timeout` around a pending stream poll expires; dropping the stream closes the open response. Exactly one request was accepted. Rig exposes no separate cancellation-token/deadline argument on this model API. |
| No hidden retry / no tool loop | No retry is made after 503, SSE failure, truncation, or cancellation during the observation window. A tool call does not execute a tool or cause another model request; only the test's explicit second `stream` call sends request two. |
| Intent-before-network / caller-owned result | A test-only in-memory journal observed `intent:1` before the mock received HTTP request one and `commit:1` only after the response folded; explicit request two repeats that order. This is a **stub ordering demonstration only**, not Demi's production SQLite store/effect ledger or a durability claim. |

Seven deterministic tests cover these paths, including a negative control that aborts the mock before it can signal client disconnection and expects the cancellation assertion to fail. All networking in the tests is loopback. The executable emits only the synthetic IDs, token counts, and stub journal shown above.

## Source/API inspection

The inspected source is the crates.io unpacked `rig-core-0.44.0` source (also pinned in the spike lock):

- `src/driver.rs`: `Model::stream` opens one low-level operation; `Model::open` calls the bound transport once. The API returns `Streamed` directly, not an agent/turn runner.
- `src/streaming/mod.rs`: `Streamed` exposes typed events and a final fold; its API docs explicitly say dropping the stream cancels it. It does not expose a cancellation token or deadline parameter.
- `src/driver/http_transport.rs`: the streaming path issues `send_streaming` and frames the returned body; no retry loop is present.
- `src/providers/openai/wire/chat.rs`: Chat Completions SSE decodes text/tool-call fragments, normalized call IDs, usage, provider error envelopes, and terminal/truncated replies.
- `src/completion/message.rs`: `ToolCall::result` copies the call ID into the result; tool result content is represented separately from assistant tool-call content.
- `src/error.rs`: provider errors preserve status/body/request metadata and include a `retryable` classification. Classification is not an automatic retry policy; the low-level driver does not replay the request.

The spike does not depend on `rig-agent` and never invokes an agent API. Demi remains responsible for authorizing/executing tools, persistence, transcript commits, caller deadlines, and any deliberate retry policy.

## Version, compatibility, license, and footprint

`cargo info` reports:

| Crate | Version | License | Declared MSRV |
|---|---:|---|---:|
| `rig-core` | 0.44.0 | MIT | 1.95.0 |
| `rig-http` | 0.44.0 | MIT | 1.95.0 |
| `rig-reqwest` | 0.44.0 | MIT | 1.95.0 |
| `reqwest` (Rig transport dependency) | 0.13.5 | MIT OR Apache-2.0 | 1.85.0 |

Rig crates identify `https://github.com/0xPlaygrounds/rig` as their repository. The spike is tested on Linux x86_64 using Rust 1.99.0; no cross-platform matrix or independent security audit was run. The spike manifest declares Rust 1.95; `cargo +1.89.0 check --manifest-path spikes/rig/Cargo.toml --locked --all-targets` is an expected failure and reports `rig-core`, `rig-http`, and `rig-reqwest` require Rust 1.95, with `ordered-float` 5.5.0 requiring Rust 1.90.

With `rig-core` defaults disabled, `cargo tree` reports 19 direct normal dependencies under `rig-core`; the spike separately pins `rig-reqwest` 0.44.0 as its transport. The standalone normal dependency graph has 178 unique packages and the lockfile has 213 package entries. The Rustls/Reqwest path adds a substantial HTTP/TLS graph; the 0.44.0 core is not a small single-purpose provider crate. No footprint is added to Demi's root lock/workspace.

## Validation evidence

Observed with Rust 1.99.0 and the standalone lockfile:

- `cargo fmt --manifest-path spikes/rig/Cargo.toml --all -- --check` — pass.
- `CARGO_TARGET_DIR=/tmp/demi-rig-target cargo clippy --manifest-path spikes/rig/Cargo.toml --all-targets --locked -- -D warnings` — pass.
- `CARGO_TARGET_DIR=/tmp/demi-rig-target cargo test --manifest-path spikes/rig/Cargo.toml --locked --all-targets` — pass, 7 tests.
- `CARGO_TARGET_DIR=/tmp/demi-rig-target cargo build --manifest-path spikes/rig/Cargo.toml --locked` — pass.
- `CARGO_TARGET_DIR=/tmp/demi-rig-target cargo run --manifest-path spikes/rig/Cargo.toml --locked --quiet` — pass; sanitized line above.
- `cargo +1.89.0 check ...` — expected MSRV rejection, detailed above.

## DMI-006 direction

This original recommendation was implemented by DMI-006; it is not an outstanding task. Current adapter validation uses production fixtures, not the retired standalone workspace.

Proceed with a **Demi-owned adapter using low-level Rig as the candidate**, not Rig's agent loop. Keep typed stream events, final output, usage and structured errors in the Demi-neutral contract. Persist intent before a call; explicitly own cancellation/deadline, no-retry policy, authorized tool execution and final commits. DMI-006 must decide and validate how an adapter with minimum Rust 1.96 fits the future application while the *current* core stays 1.89, audit the substantial dependency graph, and test the production provider path (this mock is not real-provider proof). Switch to direct wire parsing only if the actual integration fails a required capability/boundary or its audited cost proves unacceptable; record evidence for that choice.
