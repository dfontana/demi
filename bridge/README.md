# demi-bridge

The Pi extension that connects a Demi-launched Pi process to demid (DESIGN §3, §11). The extension itself arrives in M2-03; for now this directory holds only its protocol types.

`src/protocol.ts` is **generated**; don't edit it. It is produced from `schema/demi-protocol.schema.json` by `crates/demi-protocol/src/ts.rs`, and a test (`typescript_snapshot_is_current`) fails when it is stale, as `schema_snapshot_is_current` does for the schema. After changing a type in `demi-protocol`, regenerate both:

```sh
DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --locked
```

The generator needs no Node or npm. To type-check the output, run any `tsc` with `--strict` over it (no dependencies; Node's type stripping also loads it).
