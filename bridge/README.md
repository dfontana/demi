# demi-bridge

A thin Pi extension embedded by `demi-adapters` under XDG data as `demi/bridge/<sha256>/`. Only Demi launches pass `--extension`; plain Pi and `~/.pi` are untouched. Nine native tools (`dispatch`, `send`, `agents`, `stop`, `remove`, `wait`, `result`, `inbox`, `answer`) use the lifecycle-scoped daemon RPC client. No agent loop or provider client is added.

All eight sources (`index.ts`, `client.ts`, generated `protocol.ts`, `tools.ts`, `delivery.ts`, `requests.ts`, `director-prompt.ts`, `environment.ts`) are hashed, installed and verified together. Pi supplies its extension API and TypeBox; runtime code uses Node built-ins and relative sources, with no npm dependencies. For `DEMI_ROLE=director`, a structured system-prompt section adds guidance alongside the owner's `APPEND_SYSTEM.md`, which Pi discovers itself; every other Demi agent gets a worker section (`demi_worker`) the same way. The director section names it from its current daemon row (optional `[director].name`), looked up each turn with a 2 s timeout and last-good/generic fallback; daemon restarts can rename an existing session without replacing it. The name never travels in a worker's launch environment or spec. Worker identity stays cached until relaunch as before, including its parent's name. A surviving older bridge needs a harness relaunch to gain the named director prompt.

Dispatch queues at capacity; `no_queue: true` requests refusal. Already-queued sends cannot bypass admission. Rows show explicit parent ids. MCP names/inherit/none selections are forwarded; dispatch snapshots the generic `Symbol.for("pi-extensions.subagent.environment-providers.v1")` registry without importing the MCP extension. The daemon persists those values for relaunch/attach and masks stale daemon-startup MCP state.

Attached result/request pushes call `pi.sendMessage` with `triggerTurn:true, deliverAs:"followUp"`. Only the matching custom `message_end` acknowledges acceptance, not its void return. The hook precedes session append, so this is not durable-write evidence. Unacknowledged batches stay pending for reconnect/lease return; repeats retain worker id/turn or request id. Requests go to the direct parent and remain in the owner's inbox; agent `inbox`/`answer` calls are subtree-scoped, first accepted answer wins. Request blocks carry the body as plain JSON plus an `answer with: …` hint line (`formatRequests` matches demid's headless text). `answer` takes `answer`/`content`/`option_id`/`action` (accept by default) and wraps them into the `InteractionResponse` envelope for the open request's kind (looked up with `requests.list`); a full envelope in `response` passes through. Result blocks for `error`/`rate_limited` turns end with `error: <message>`. The native `wait` runs on its own identity-bound connection and closes it when Pi aborts the tool (or the session shuts down), so it rejects promptly and demid releases the wait instead of claiming a later result.

`src/protocol.ts` is generated from `schema/demi-protocol.schema.json` by `crates/demi-protocol/src/ts.rs`; staleness tests cover both:

```sh
DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --locked
node --test --experimental-strip-types bridge/test/*.test.ts
```

Cargo also runs Node tests through `demi-it` (Node 22.19+). Strict TypeScript checks use installed Pi declarations and host TypeBox read-only; no package installation.
