# DMI-009 — Workspace path and symlink confinement

- **Phase / priority:** 1 MVP security gate / P0
- **Status:** Done — Linux handle-relative read/inspection capability, 10 adversarial tests; [evidence/limits](../research/workspace-confinement.md). Not yet connected to tools; no writes.
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-004](DMI-004-wasmtime-readonly-spike.md)
- **Design:** [Security](../SECURITY.md)

## Deliver

Implement a shared host path resolver for granted roots. Cover existing and not-yet-existing targets, platform separators, symlinks and time-of-check/time-of-use concerns. Both native and future Wasm filesystem tools must call it; never duplicate weaker path-prefix checks in adapters.

## Acceptance

- Absolute escape, `..`, alternate separators, NUL/encoded tricks and symlink escape are rejected.
- Validation is performed against canonical/handle-relative workspace identity, not string prefix. Existing symlink and destination revalidation behavior is explicit.
- Race-sensitive operations use directory-handle/no-follow primitives where supported, or a documented safe fallback that refuses unsafe cases.
- Denials are visible and do not reveal content from outside the grant.

## How to test

Test traversal, symlink chains, dangling links/new targets, link replacement between validation/use, case and Unicode normalization on supported OSes. Add adversarial tests for two roots where one path string has the other as a prefix.
