# demi-bridge

A thin Pi extension embedded by `demi-adapters` and installed under the XDG data directory as `demi/bridge/<sha256>/`. Pi loads it only when Demi passes `--extension`; it is not installed in or discovered from `~/.pi`. M2-04/05/07 adds eight native Pi tools (`dispatch`, `send`, `agents`, `stop`, `wait`, `result`, `inbox`, `answer`) on top of the lifecycle-scoped daemon RPC client. The extension registers no agent loop or provider client; demid remains the dispatcher.

The extension has no npm dependencies. Pi's host-provided extension API and TypeBox are imported without bundling; runtime code uses only `node:net` and the relative TypeScript sources. `index.ts`, `client.ts`, generated `protocol.ts`, `tools.ts`, `delivery.ts` and `requests.ts` are embedded and installed together so relative imports resolve. Pi 1.4.0 documents `typebox` as host-provided and its extension loader maps the `typebox` specifier to Pi's own copy.

Attached result and request pushes use `pi.sendMessage` with `triggerTurn:true, deliverAs:"followUp"`: idle starts a turn, busy queues one. Because Pi's API returns void and hides async errors, only the matching custom `message_end` acknowledges acceptance. The extension hook precedes Pi's session append, so this is not a durable-write guarantee. Without an acknowledgement, demid keeps the batch pending for reconnect/lease return. Repeated result blocks retain the worker id and turn; repeated requests retain the request id. Requests are routed to the direct agent parent while remaining in the owner's inbox, and `inbox`/`answer` are subtree-scoped for agent callers.

`src/protocol.ts` is **generated**; don't edit it. It is produced from `schema/demi-protocol.schema.json` by `crates/demi-protocol/src/ts.rs`, and a test fails when it is stale, as the schema snapshot test does. After changing a type in `demi-protocol`, regenerate both:

```sh
DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --locked
```

Bridge tests use Node's built-in runner, with no package install:

```sh
node --test --experimental-strip-types bridge/test/*.test.ts
```

Cargo runs these tests through `demi-it`; Node 22.19+ is required. TypeScript source can be checked with a strict `tsc` invocation, using Pi's declarations for the type-only host API import.
