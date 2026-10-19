# DMI-019 — Versioned WIT tool host, capability manifest, and authoring kit

- **Phase / priority:** 3 Extensibility / P0
- **Status:** Planned
- **Depends on:** [DMI-004](done/DMI-004-wasmtime-readonly-spike.md), [DMI-007](done/DMI-007-effect-ledger-crash-matrix.md), [DMI-014](done/DMI-014-client-command-event-api.md), [DMI-018](DMI-018-runtime-install-performance-baseline.md)
- **Design:** [ADR-0003](../decisions/0003-wasm-capability-boundary.md), [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Security](../SECURITY.md)

## Deliver

Turn the spike into a minimal production component contract and portable authoring kit. Define versioned WIT worlds, component manifest/digest, portable schema subset, effect classes, host grant scopes, lifecycle/reload rules, cancellation and bounded partial/final results. Component calls remain subject to explicit guest capability grants and host effect policy; ADR-0005's ordinary native authority does not grant ambient access to guests, packages, or remote callers. Do not assume every native operation needs a per-operation approval, and do not let native task authority bypass guest grants. Publish version-pinned bindings/build instructions and minimal host-tested authoring examples in at least two guest languages. These examples demonstrate the contract; they do not promise automatic support for any language, compiler, or toolchain.

## Acceptance

- ABI mismatch, undeclared import, invalid schema and ungranted host call fail closed with actionable errors.
- No ambient filesystem/network/process/environment/credential WASI access; only explicit host capabilities are available.
- Tool annotations never grant authority; nested calls are re-authorized and effect-ledger recorded.
- Component/memory/fuel/deadline/output limits and generation-safe cancellation are tested.
- Failed guest load/execution falls back to native safe behavior/plain diagnostics; in-flight call pins component version and grant.
- SDK documentation and examples in at least two guest languages compile to the tested component ABI and pass the same conformance fixture suite. Each example records its explicit toolchain/version; untested languages are not claimed as supported.

## How to test

Positive read-only fixture plus negative import, manifest, scope, size, fuel/deadline, cancellation/reload and stale-handle tests. Build and run the two documented guest-language examples in CI where their pinned toolchains are available; verify both satisfy the same ABI/conformance suite. Verify all effects leave host ledger evidence and all denials leave the durable workspace unchanged.
