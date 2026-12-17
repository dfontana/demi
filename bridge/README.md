# Demi's Pi bridge

Demi loads this extension only in its own Pi processes. There is no separate extension installation or runtime npm install; Pi supplies the extension API and TypeBox. For a breaking daemon/bridge upgrade, [quiesce the old runtime](../docs/OPERATIONS.md#upgrade-an-existing-runtime) first: a surviving Pi process does not replace its extension when demid restarts.

Demi's `/model` picker asks the live, target agent's RPC bridge for its resolved Pi model scope. The additive `bridge.modelScope` query and `bridge.modelScopeReply` are scoped to that connection; they do not change the protocol version or affect other bridge operations. A missing, outdated or unresponsive bridge makes the picker unavailable; it never falls back to the provider catalogue. A Pi process surviving a daemon upgrade still has its old extension until reloaded or relaunched. The `demi data models` CLI and `/thinking` picker keep their existing behavior.

Only directors register `prior_sessions`. On an explicit call it asks for
one page of this director's existing archived Pi session paths. It never
opens the files or injects them into a prompt. Starting fresh is an owner
TUI action, not a bridge tool.

## Lightweight-project leads

For these headless leads, Demi launches Pi without discovered extensions (including built-ins) or MCP, declines project-local trust, and selects only native `read`/`ls` and the bridge's workspace request and implementer coordination tools. The bridge also blocks other and nested model tool calls and rejects Pi's native shell RPC. The daemon remains responsible for admitting a verified isolated implementation worker and authorizing coordination. The discussion lead never takes on the worker's tools or attaches to interactive Pi.

This is a model tool and launch policy, not an OS sandbox. Demi still uses the configured Pi executable and its user model/auth settings. Models that need a separately loaded provider extension are not available in this profile. Custom launchers are trusted to honor Pi's flags; conflicting explicit Pi tool, session, or resource arguments in the configured command prefix are refused. Pi-managed startup of owner-configured packages is distinct from the model tool policy. See [upstream integration notes](../docs/REFERENCE.md#pi-rpc).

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

To check the restricted tool surface and ordinary model configuration against a local Pi CLI, run `DEMI_TEST_PI_CLI="$(command -v pi)" node --experimental-strip-types --test bridge/test/lightweight.pi.ts`. It uses a disposable configuration, runs Pi offline, and never submits a model prompt. The check has been exercised with Pi 1.6.0 and 1.10.0; that is not a claim about every Pi version.
