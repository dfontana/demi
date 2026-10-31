# demi-bridge

A thin Pi extension embedded by `demi-adapters` under the XDG data directory as `demi/bridge/<sha256>/`. Only Demi launches pass `--extension`; nothing is installed in `~/.pi`, and plain Pi is untouched. Six native tools (`dispatch`, `send`, `agents`, `stop`, `wait`, `result`) use the lifecycle-scoped daemon RPC client. No agent loop or provider client is added. Dispatch queues at capacity; `no_queue: true` requests refusal. Sending to an already queued worker refuses rather than bypassing admission. Compact rows use explicit parent ids.

There are no npm dependencies. Pi supplies its extension API and TypeBox; runtime code uses `node:net` and relative sources. All six sources (`index.ts`, `client.ts`, generated `protocol.ts`, `tools.ts`, `delivery.ts`, `director-prompt.ts`) are hashed, installed and verified together. For `DEMI_ROLE=director`, a `before_agent_start` system-prompt section adds director guidance without replacing the owner's addendum or profile composition.

Attached result pushes call `pi.sendMessage` with `triggerTurn:true, deliverAs:"followUp"`: idle starts a turn, busy queues one. The void API return is not acceptance; only the matching custom `message_end` acknowledges the batch. That hook precedes Pi's session append, so it is not an fsync guarantee. Unacknowledged results stay pending for reconnect/lease return; repeats retain worker id and turn.

`src/protocol.ts` is **generated** from `schema/demi-protocol.schema.json` by `crates/demi-protocol/src/ts.rs`; staleness tests cover both. Regenerate with:

```sh
DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --locked
```

Tests use Node's built-in runner without package installation:

```sh
node --test --experimental-strip-types bridge/test/*.test.ts
```

Cargo also runs these through `demi-it` (Node 22.19+). Strict TypeScript checks use the installed Pi declarations and host TypeBox read-only.
