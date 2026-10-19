# DMI-040 — Automatic discovery of lazy skills and prompt templates

- **Phase / priority:** 1 MVP redesign / P1
- **Status:** In progress
- **Depends on:** [DMI-013](done/DMI-013-on-demand-skills.md), [DMI-032](DMI-032-emissary-delegation-and-advisors.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../ARCHITECTURE.md), [Security](../SECURITY.md)

## Deliver

Replace the current resources administration/apply workflow with automatic discovery of text-only user/project skills and prompt templates, without a project trust prompt. Use the Agent Skills format where appropriate. Advertise skill name and description; load full instructions and companion files lazily when relevant, and permit explicit skill selection. Prompt templates expand into ordinary user input, not hidden system/developer context. Define conventional locations, user/project overrides, collisions, reload behavior, and relative companion-file resolution.

Treat discovered text as potentially hostile instructions. Preserve source/provenance and clearly distinguish untrusted skill/prompt content from trusted host policy. Automatic text discovery does **not** authorize installing packages, starting MCP servers, loading executable extensions, broadening guest imports, or granting native tools. Do not revive the old owner/agent/command JSON registration flow.

## Implementation progress — 2026-10-19

Conventional resource-discovery implementation work has started, but no DMI-040 functionality is yet reported as delivered. Existing DMI-013 explicit resource APIs/consumer are historical bounded behavior and do not satisfy this ticket. Keep In progress until implementation, review, and validation evidence are available.

## Acceptance

- Conventional user and project locations are discovered automatically without requiring a trust confirmation; metadata is bounded and bodies remain unloaded until selection/relevance.
- Skill descriptions can be offered to the model; selected body/companion files resolve with source identity and provenance. Explicit selection works even when automatic relevance selection does not.
- Prompt templates expand into user input with defined variables and limits; they are never silently injected as trusted system policy.
- Collision, precedence, reload, malformed metadata, missing companion file, symlink/path behavior, and unreadable source errors are deterministic and documented.
- Discovery and template expansion themselves never execute handlers, install code, grant tools, or start MCP/extension services. Loaded text may influence model actions through already-authorized native tools; do not claim prompt-injection prevention or guaranteed nonexecution. Host role/limit decisions remain host-owned, no project trust prompt is introduced for text discovery, and no package trust is inferred.
- Resource output is bounded and source provenance is visible in context diagnostics; tests never expose actual user resource roots or database contents.

## How to test

Use temporary user/project roots and adversarial fixtures to test discovery, metadata-only listing, lazy body/companion resolution, overrides/collisions, reload, prompt variable expansion, malformed/oversized content, traversal/symlink handling, untrusted markers, and no executable side effects or grant changes. No network or user resource directory is used.

## Non-goals

No automatic executable skill handlers, package installation during discovery, marketplace trust, Wasm guest source, MCP startup during discovery, hidden system injection, permission grant, or guarantee that discovered instructions are safe.
