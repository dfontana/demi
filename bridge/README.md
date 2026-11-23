# demi-bridge

A thin Pi extension embedded by `demi-adapters` under XDG data as `demi/bridge/<sha256>/`. Only Demi launches pass `--extension`; plain Pi and `~/.pi` are untouched. Eleven native tools (`dispatch`, `send`, `agents`, `stop`, `remove`, `wait`, `result`, `inbox`, `answer`, `board_read`, `board_post`) use the lifecycle-scoped daemon RPC client. Board reads and posts are deliberate pull-only coordination: no board text is injected into prompts, and posts never notify, wake, or steer agents. No agent loop or provider client is added.

All eleven sources (`index.ts`, `client.ts`, generated `protocol.ts`, `tools.ts`, `boards.ts`, `delivery.ts`, `director-prompt.ts`, `requests.ts`, `environment.ts`, `acked-push.ts`, `util.ts`) are hashed, installed and verified together. Pi supplies its extension API and TypeBox; runtime code uses Node built-ins and relative sources, with no npm dependencies. For `DEMI_ROLE=director`, a structured system-prompt section adds guidance alongside the owner's `APPEND_SYSTEM.md`, which Pi discovers itself; every other Demi agent gets a worker section (`demi_worker`) the same way. The director section names it from its current daemon row (optional `[director].name`), looked up each turn with a 2 s timeout and last-good/generic fallback; daemon restarts can rename an existing session without replacing it. The name never travels in a worker's launch environment or spec. Worker identity stays cached until relaunch as before, including its parent's name. A surviving older bridge needs a harness relaunch to gain the named director prompt.

Dispatch queues at capacity; `no_queue: true` requests refusal. Already-queued sends cannot bypass admission. Rows show explicit parent ids. MCP names/inherit/none selections are forwarded; dispatch snapshots the generic `Symbol.for("pi-extensions.subagent.environment-providers.v1")` registry without importing the MCP extension. The daemon persists those values for relaunch/attach and masks stale daemon-startup MCP state.

Attached result/request pushes call `pi.sendMessage` with `triggerTurn:true, deliverAs:"followUp"`. Claims that arrive while Pi runs are held and sent together, results first, as one custom message when the run settles (an aborted run's are appended without a turn); an idle Pi gets them after a 25 ms join window. Each claim is still acknowledged with exactly its own ids. Only the matching custom `message_end` acknowledges acceptance, not its void return. The hook precedes session append, so this is not durable-write evidence. Unacknowledged batches stay pending for reconnect/lease return; repeats retain worker id/turn or request id. Requests go to the direct parent and remain in the owner's inbox; agent `inbox`/`answer` calls are subtree-scoped, first accepted answer wins. Request blocks carry the body as plain JSON plus an `answer with: …` hint line (`formatRequests` matches demid's headless text). `answer` takes `answer`/`content`/`option_id`/`action` (accept by default) and wraps them into the `InteractionResponse` envelope for the open request's kind (looked up with `requests.list`); a full envelope in `response` passes through. Result blocks for `error`/`rate_limited` turns end with `error: <message>` (none for an empty error); a literal `</agent-result` in a body is written `<\/agent-result`. The native `wait` runs on its own identity-bound connection and closes it when Pi aborts the tool (or the session shuts down), so it rejects promptly and demid releases the wait instead of claiming a later result. Pi's abort signal also cancels the backoff between retries.

`src/protocol.ts` is generated from `schema/demi-protocol.schema.json` by `crates/demi-protocol/src/ts.rs`. The single Rust catalogue in `demi_protocol::daemon::method` declares all served methods; the schema and `protocol.ts` cover only the ones listed in `demi_protocol::schema::BRIDGE_METHODS` (and the notifications in `BRIDGE_NOTIFICATIONS`), with their params/results as `x-daemon-methods` metadata and only the types they reach. To call another method from the bridge, add it to that list and regenerate. Generated `method`/`notification` constants, the `Methods` map and `Notification` union are used by normal calls, isolated calls and push handlers; no arbitrary method/return generic is exposed. Calls take a method and its params (`call(method, ...params)`). Results keep the wire shapes: `agents.send` is a `Disposition` string and `agents.result` remains nullable. Unknown push methods and malformed push envelopes/claim collections are ignored; payloads/replies from the same-user daemon are not fully schema-validated. Generated limits retain milliseconds and UTF-8 bytes, not seconds or character counts. These schemas describe tolerant Rust reader forms, not serialization-exact required properties: `workspaces.forget` always emits nullable `keptEdits`/`cacheWarning`, but TS still permits their omission. Exact writer contracts would require a separate serialization/output schema graph rather than tightening the shared backward-compatible reader vocabulary. The generators sit behind the `demi-protocol/codegen` feature, which its tests enable through a dev-dependency (release builds exclude it), so `cargo test --workspace` checks both snapshots. Check staleness without rewriting files, or deliberately regenerate both snapshots:

```sh
cargo test -p demi-protocol --offline --locked
DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --test codegen --offline --locked
node --test --experimental-strip-types bridge/test/*.test.ts
```

Demi-managed children use `parentId`.

Cargo also runs the dependency-free Node tests through `demi-it` (Node 22.19+). Strict type checking is separate: `bridge/tsconfig.json` checks bridge sources, Node tests, and the positive/negative call contracts in `test/contracts.types.ts` (not executed by Node).

Provision ignored `bridge/node_modules` with existing TypeScript 5.4+, the `@earendil-works/pi-coding-agent` package for the Pi version being checked, that Pi's TypeBox version, and `@types/node` for the supported Node version being checked (22.19 is the minimum). Use the real packages with their dependencies intact, not declaration stubs. Keep `bridge/node_modules` a directory (jj can track a symlink at that path) and link packages into it. For an existing Pi installation that keeps TypeBox nested, run from the repo root:

```sh
pi_pkg=/absolute/path/to/node_modules/@earendil-works/pi-coding-agent
mkdir -p bridge/node_modules/@earendil-works bridge/node_modules/@types
ln -s "$pi_pkg" bridge/node_modules/@earendil-works/pi-coding-agent
ln -s "$pi_pkg/node_modules/typebox" bridge/node_modules/typebox
ln -s /absolute/path/to/node_modules/@types/node bridge/node_modules/@types/node
ln -s /absolute/path/to/node_modules/typescript bridge/node_modules/typescript
```

Run the compiler directly from the repo root:

```sh
node bridge/node_modules/typescript/bin/tsc -p bridge
```

This emits no files, installs nothing, and uses no network. Missing dependencies are errors, not a skipped check: Node reports a missing compiler if that path is unprovisioned; with an existing compiler (e.g. `tsc -p bridge`), TypeScript reports missing types/modules. The check uses dependency declarations but does not type-check their internals (`skipLibCheck`).
