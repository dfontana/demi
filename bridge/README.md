# Demi's Pi bridge

Demi loads this extension only in its own Pi processes. There is no separate extension installation or runtime npm install; Pi supplies the extension API and TypeBox. For a breaking daemon/bridge upgrade, [quiesce the old runtime](../docs/guide.md#upgrade-and-rollback) first: a surviving Pi process does not replace its extension when demid restarts.

Demi's `/model` picker asks the live, target agent's RPC bridge for its resolved Pi model scope. The additive `bridge.modelScope` query and `bridge.modelScopeReply` are scoped to that connection; they do not change the protocol version or affect other bridge operations. A missing, outdated or unresponsive bridge makes the picker unavailable; it never falls back to the provider catalogue. A Pi process surviving a daemon upgrade still has its old extension until reloaded or relaunched. The `demi data models` CLI and `/thinking` picker keep their existing behavior.

Only directors register `prior_sessions`. On an explicit call it asks for
one page of this director's existing archived Pi session paths. It never
opens the files or injects them into a prompt. Starting fresh is an owner
TUI action, not a bridge tool.

## Lightweight-project leads

These headless leads use Pi's trusted user extensions (including provider registrations) and user model/auth settings. Demi declines project-local trust and selects native `read`/`ls`, the bridge's workspace request and implementer coordination tools, and MCP. A compatible installed producer handles `/mcp` on this writer, just as in General. On `request_workspace`, the bridge forwards only that writer's bounded MCP enablement snapshot, when available; it does not forward other environment-provider values. Explicit MCP launch selections still take precedence. The tool gate rejects shadowed native names, unrelated and nested model tool calls, and Pi's native shell RPC. The daemon still verifies the isolated implementation workspace and authorizes coordination. The discussion lead never takes on the worker's tools or attaches to interactive Pi.

This is a model tool and launch policy, not an OS sandbox. Owner-installed extensions run trusted code. Custom launchers must honor Pi's flags. Demi preserves explicit denials and refuses conflicting tool, session, or resource arguments in the configured command prefix. Existing running planners need a normal session-preserving relaunch before the new bridge and profile apply. See [upstream integration notes](../docs/architecture.md#mcp-extension).

## Project handling

Handback changes the handler without starting a director turn or sending a note, decision, or transcript. The bridge keeps the legacy `handback` acknowledgement for already-accepted deliveries; it does not create new return notes. Inbox **Answer Once** uses a separate owner-decision notification and does not transfer handling.

## Generated contracts and checks

The Rust method catalogue is authoritative. Export bridge-facing methods or notifications through the Rust schema generator; do not edit `src/protocol.ts` or the checked-in schema by hand. The schema describes tolerant Rust readers, not a guarantee that writers omit fields marked optional. `cargo test --workspace --locked` checks the generated snapshots and runs the Node tests (Node 22.19+).

```sh
cargo test -p demi-protocol --offline --locked
DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --test codegen --offline --locked # intentional regeneration
node --test --experimental-strip-types bridge/test/*.test.ts
```

## Provision strict TypeScript and SDK tests

Use real dependencies, not declaration stubs. Keep `bridge/node_modules` a directory (not a single symlink, which jj can track). For an existing Pi installation with nested dependencies, link the packages from the repo root; adjust paths to match your installation:

```sh
pi_pkg=/absolute/path/to/node_modules/@earendil-works/pi-coding-agent
mkdir -p bridge/node_modules/@earendil-works bridge/node_modules/@types
ln -s "$pi_pkg" bridge/node_modules/@earendil-works/pi-coding-agent
ln -s "$pi_pkg/node_modules/typebox" bridge/node_modules/typebox
ln -s "$pi_pkg/node_modules/@earendil-works/pi-ai" bridge/node_modules/@earendil-works/pi-ai
ln -s /absolute/path/to/node_modules/@types/node bridge/node_modules/@types/node
ln -s /absolute/path/to/node_modules/typescript bridge/node_modules/typescript
node bridge/node_modules/typescript/bin/tsc -p bridge
```

Use TypeScript 5.4 or newer, Node types for the supported Node version, and the Pi package and TypeBox version being checked. The compiler check emits nothing and is separate from the Node runtime tests. Missing dependencies are errors, not a skipped check.

Run `node --experimental-strip-types --test bridge/test/pi.journeys.ts` with the Pi 1.6.0 SDK and its matching Pi AI package provisioned under `bridge/node_modules`. The journeys import those packages, not the `pi` executable on `PATH`. The SDK journeys use a scripted provider and disposable Unix peer: no credentials or live model calls. They exercise Pi's extension behavior, not the real daemon or terminal; Rust integration tests exercise those paths with scripted Pi/zmx peers.

To check trusted provider discovery and the restricted tool surface against a local Pi CLI, run `DEMI_TEST_PI_CLI="$(command -v pi)" node --experimental-strip-types --test bridge/test/lightweight.pi.ts`. The check uses disposable configuration and a synthetic user provider; it does not use real credentials or make model requests.
