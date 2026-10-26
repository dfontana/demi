# demi-bridge (M1 session trace only)

Pi loads `index.ts` with `--extension` on **every** daemon launch. The daemon
embeds/installs this file automatically; no `pi install` or `~/.pi` edits.
Only `DEMI_SESSION_TRACE` enables the hook. No dispatch tools or sockets.

```sh
node generate.mjs             # Rust JSON Schema -> selected TS types
node generate.mjs --check
npm ci --ignore-scripts --legacy-peer-deps
# Typecheck against an installed Pi package, without starting Pi:
PI_PACKAGE=/absolute/path/to/@earendil-works/pi-coding-agent npm run typecheck
npm test                      # Node >=22.18 (native TypeScript stripping)
```

`BRIDGE_NODE_MODULES` can point to installed TypeScript 5.9.3 and @types/node
24.12.4 instead of installing dev tools. The typecheck needs the pinned Pi 1.2.0 package
for its host declarations only (`PI_PACKAGE` points at an installed copy). Tests use fake callbacks and temporary files;
no credentials/network/Pi process. Types in `generated.ts` are generated from
`schema/demi-protocol.schema.json`, never hand-maintained.

CLI integration and recovery behavior: `crates/demi-daemon/ATTACH.md`.
