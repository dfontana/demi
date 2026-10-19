**Archive note:** Status remains **Done** for this ticket's original bounded scope; it does not accept the integrated ADR-0005 workflow. This ticket is retained as historical evidence.

# DMI-009 — Workspace path and symlink confinement

- **Phase / priority:** 1 MVP security gate / P0
- **Status:** Done for the Linux library slice — handle-relative read/inspection capability; [evidence/limits](../../research/workspace-confinement.md). Consumed by the opt-in DMI-008 library read host; no writes. macOS confinement and registered-identity backend remains outstanding and fails closed.
- **Depends on:** [DMI-001](DMI-001-scripted-durable-kernel.md), [DMI-004](DMI-004-wasmtime-readonly-spike.md)
- **Design:** [Security](../../SECURITY.md)

## Deliver

Implement a shared host path resolver for granted roots. Cover existing and not-yet-existing targets, platform separators, symlinks and time-of-check/time-of-use concerns. Both native and future Wasm filesystem tools must call it; never duplicate weaker path-prefix checks in adapters.

Host scope is Linux and macOS only; Windows is explicitly out of scope. Follow-up macOS work must provide equivalent confinement and pinned-root registration identity with adversarial tests before enabling filesystem operations; the Linux completion is not a macOS parity claim.

## Acceptance

- Absolute escape, `..`, alternate separators, NUL/encoded tricks and symlink escape are rejected.
- Validation is performed against canonical/handle-relative workspace identity, not string prefix. Existing symlink and destination revalidation behavior is explicit.
- Race-sensitive operations use directory-handle/no-follow primitives where supported, or a documented safe fallback that refuses unsafe cases.
- Denials are visible and do not reveal content from outside the grant.

## How to test

Test traversal, symlink chains, dangling links/new targets, link replacement between validation/use, case and Unicode normalization on supported OSes. Add adversarial tests for two roots where one path string has the other as a prefix.
