# demi-bridge

A thin Pi extension embedded by `demi-adapters` and installed under the XDG data directory as `demi/bridge/<sha256>/`. Pi loads it only when Demi passes `--extension`; it is not installed in or discovered from `~/.pi`. M2-03 provides only the lifecycle-scoped daemon RPC client (`hello`, calls, notifications and reconnect). It intentionally registers no tools, commands or flags; M2-04 adds dispatch tools.

The extension has no npm dependencies. Pi's host-provided extension type is imported type-only; runtime code uses only `node:net` and the relative TypeScript sources. `index.ts`, `client.ts` and generated `protocol.ts` are embedded and installed together so the relative import resolves.

`src/protocol.ts` is **generated**; don't edit it. It is produced from `schema/demi-protocol.schema.json` by `crates/demi-protocol/src/ts.rs`, and a test fails when it is stale, as the schema snapshot test does. After changing a type in `demi-protocol`, regenerate both:

```sh
DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --locked
```

Bridge tests use Node's built-in runner, with no package install:

```sh
node --test --experimental-strip-types bridge/test/*.test.ts
```

Cargo runs these tests through `demi-it`; Node 22.19+ is required. TypeScript source can be checked with a strict `tsc` invocation, using Pi's declarations for the type-only host API import.
