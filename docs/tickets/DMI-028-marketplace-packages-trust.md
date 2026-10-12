# DMI-028 — Marketplace, package installation and trust lifecycle

- **Phase / priority:** 3 Extensibility / P1
- **Status:** Planned
- **Depends on:** [DMI-013](DMI-013-on-demand-skills.md), [DMI-019](DMI-019-versioned-wit-tool-host.md), [DMI-024](DMI-024-wasm-skill-resources.md)
- **Design:** [Security](../SECURITY.md), [extension requirements](../research/extension-requirements.md)

## Deliver

Provide user/project-scoped package/resource sources with pinned refs/versions and content digest, selective resource install, enable/disable/update, provenance/grant review and visible failures. Separate package trust from runtime capability. Project trust does not authorize code or instructions.

## Acceptance

- Resolver rejects lexical traversal and canonicalized symlink escapes; package installs stay within managed source root.
- Package/source/version/digest/WIT ABI/requested grants are recorded. Changed bytes, provenance or expanded permissions require review before activation.
- Global/project merge rules are deterministic; invalid source does not disable unrelated packages; updates use pinned ref and do not silently execute.
- Imported skill text remains untrusted instructions; components receive only explicit grants. Reload occurs deliberately and preserves stable durable task/agent data.
- No general shell/network/filesystem privilege is granted to an installer component; host owns fetch/install path.

## How to test

Temp local repositories and fixtures for pinned update, digest change, trust/grant change, global/project precedence, disable/reload, corrupt package, traversal and symlink escape. Verify installation failures are visible/nonfatal to other sources and no package code runs before grant.
