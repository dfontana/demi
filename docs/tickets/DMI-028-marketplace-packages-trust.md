# DMI-028 — Marketplace, package installation and trust lifecycle

- **Phase / priority:** 3 Extensibility / P1
- **Status:** Planned
- **Depends on:** [DMI-013](done/DMI-013-on-demand-skills.md), [DMI-019](DMI-019-versioned-wit-tool-host.md), [DMI-024](DMI-024-wasm-skill-resources.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Security](../SECURITY.md), [extension requirements](../research/extension-requirements.md), [native skill discovery](done/DMI-040-lazy-skills-and-prompts.md)

## Deliver

Provide user/project-scoped package/resource sources with pinned refs/versions and content digest, selective resource install, enable/disable/update, provenance/grant review and visible failures. Separate package trust from runtime capability. Project trust does not authorize code or instructions. Automatic discovery of text-only project skills/prompts under DMI-040 does not install packages, execute them, or establish package trust.

## Acceptance

- Resolver rejects lexical traversal and canonicalized symlink escapes; package installs stay within managed source root.
- Package/source/version/digest/WIT ABI/requested grants are recorded. Changed bytes, provenance or expanded permissions require review before activation.
- Global/project merge rules are deterministic; invalid source does not disable unrelated packages; updates use pinned ref and do not silently execute.
- Imported skill text remains untrusted instructions; automatically discovered native text resources do not imply package trust or component grants. Components receive only explicit grants. Reload occurs deliberately and preserves stable durable task/agent data.
- No general shell/network/filesystem privilege is granted to an installer component; host owns fetch/install path.

## How to test

Temp local repositories and fixtures for pinned update, digest change, trust/grant change, global/project precedence, disable/reload, corrupt package, traversal and symlink escape. Verify installation failures are visible/nonfatal to other sources and no package code runs before grant.
