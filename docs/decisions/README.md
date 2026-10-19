# Architecture decision records

[ADR-0005](0005-low-friction-tui-and-native-execution.md) is the accepted native product direction; DMI-031 and DMI-041 have delivered bounded components, but the integrated replacement workflow remains incomplete and unaccepted. ADR-0005 supersedes older native grant/approval, startup/reconciliation and workflow prescriptions, including the corresponding parts of ADR-0002. ADR-0001's kernel ownership, ADR-0002's durability/no-blind-replay invariants and ADR-0003's no-ambient guest boundary remain. [Bootstrap](../BOOTSTRAP-CONTRACT.md) describes still-shipped legacy behavior; [`../research/`](../research/) preserves bounded historical evidence. Remaining DMI-031–042 work and rebaselined DMI-015 are tracked in [`../ROADMAP.md`](../ROADMAP.md).

- [ADR-0001: Demi owns the durable agent kernel](0001-kernel-boundary.md)
- [ADR-0002: Transactional state and non-exactly-once external effects](0002-durability-and-effects.md)
- [ADR-0003: Wasmtime/WIT capability boundary](0003-wasm-capability-boundary.md)
- [ADR-0004: Dependency reuse and Rig decision gate](0004-dependency-reuse-and-rig-gate.md) — completed gate; production adapter supersedes retired spike source/CI.
- [ADR-0005: Conversation-first TUI and ordinary native authority](0005-low-friction-tui-and-native-execution.md) — accepted target; implementation pending.
