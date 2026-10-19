**Archive note:** Done for conventional native text-resource discovery and TUI/editor integration within this bounded contract. This does not accept DMI-015 or the integrated ADR-0005 workflow. macOS resource discovery fails closed; no macOS execution or parity is claimed.

# DMI-040 — Automatic discovery of lazy skills and prompt templates

- **Phase / priority:** 1 MVP redesign / P1
- **Status:** Done — accepted bounded text-resource discovery and editor integration; no DMI-015 acceptance implied
- **Depends on:** [DMI-013](DMI-013-on-demand-skills.md), [DMI-032](../DMI-032-emissary-delegation-and-advisors.md)
- **Design:** [ADR-0005](../../decisions/0005-low-friction-tui-and-native-execution.md), [Architecture](../../ARCHITECTURE.md), [Security](../../SECURITY.md)

## Deliver

Replace the current resources administration/apply workflow with automatic discovery of text-only user/project skills and prompt templates, without a project trust prompt. Use the Agent Skills format where appropriate. Advertise skill name and description; load full instructions and companion files lazily when relevant, and permit explicit skill selection. Prompt templates expand into ordinary user input, not hidden system/developer context. Define conventional locations, user/project overrides, collisions, reload behavior, and relative companion-file resolution.

Treat discovered text as potentially hostile instructions. Preserve source/provenance and clearly distinguish untrusted skill/prompt content from trusted host policy. Automatic text discovery does **not** authorize installing packages, starting MCP servers, loading executable extensions, broadening guest imports, or granting native tools. Do not revive the old owner/agent/command JSON registration flow.

## Accepted bounded implementation and evidence — 2026-10-19

The integrated path discovers conventional text-only resources at TUI startup without a project trust prompt: user skills under `$HOME/.agents/skills`, user prompts under `$XDG_CONFIG_HOME/demi/prompts`, project skills under `.agents/skills` and `.pi/skills`, and project prompts under `.pi/prompts`. Project resources win same-name user collisions; `.agents/skills` wins same-scope duplicates over `.pi/skills`. Metadata is available without loading full bodies. Skill instructions and companion files load lazily through one `inspect_skill` tool, with bounded list/read paging and source/path provenance preserved on returned content. Project and user content remain untrusted; provenance is not prompt-injection protection. The TUI exposes `/resources`, `/skill`, and `/prompt`, and the contextual picker surfaces discovered entries; exact built-in slash commands rank ahead of discovered resource suggestions.

Prompt templates expand only into the ordinary unsent editor buffer, never hidden system/developer context or an automatic submission. Expansion opens a full scrollable preview: Enter confirms back to the unsent editor, Escape dismisses without sending, and Ctrl+O reopens the current expansion. A later explicit submission is required. Runtime continuation text is valid JSON, and the continuation was tested against actual runtime paging to fetch the next skill page. Resource snapshots refresh explicitly on TUI restart; no live-refresh claim is made.

On Linux, resource readiness/success is reported only when the supported filesystem backend and discovery succeed. On macOS the resource filesystem path fails closed and reports discovery unavailable rather than claiming resources loaded; this is the required source behavior, not macOS validation or parity. No macOS run occurred.

The earlier partial-library worker report recorded 28 passing discovery-library tests; that was worker evidence before the TUI/model integration and is not used as acceptance evidence. Fresh independent Sol xhigh review returned exact **CLEAN in round 2 after one fix round**. Parent validation passed on Linux: Rust 1.96.1 formatting, strict workspace Clippy, **649 locked workspace tests passed / 17 ignored**, workspace build, and Unix PTY smoke; Rust 1.89.0 `demi-core` passed **273 tests**. Result manifest and logs: `/tmp/demi-post-review-parent-validation/results.json` and `/tmp/demi-post-review-parent-validation/{fmt,clippy,workspace,build,pty,core-msrv}.log`. These checks validate the tested tree and DMI-040 scope only; they do not accept DMI-015 or clear the separate DMI-032/033/035/036 review findings. See the [current review and validation handoff](../../../STATUS.md#current-unresolved-reviews-and-parent-validation-2026-10-19). No live provider, credential inspection, external-network test, or real user data was used.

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
