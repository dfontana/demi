# Upstream integration notes

These are the upstream assumptions worth rechecking when changing an integration. The checked-in fixtures and offline journeys are not evidence of live provider, terminal or macOS behavior.

## Pi RPC

- Pi's transport is stdio JSONL. Frame on LF, not every Unicode line separator; keep draining stdout even without a viewer. Closing stdin shuts down RPC Pi. An explicit `--session` path can be reused even if Pi hasn't written the file yet.
- Use `prompt` with a streaming behavior: bare `steer` and `follow_up` queue input without starting an idle run. RPC commands overlap: an idle `get_state` can race earlier prompt preflight, so attach must wait for the prompt's correlated receipt and then confirm idle. A `started` receipt can precede `agent_start`; don't treat it as completion. `agent_end` can precede a retry or post-compaction continuation; use `agent_settled` for outer-turn settlement. Cancel open extension dialogs explicitly before abort: a tool that passes no abort signal can otherwise keep the abort waiting.
- The `ask_user_question` RPC fallback uses two distinct dialog IDs for a single-select custom reply: selecting the final numbered, descriptionless row opens an input; cancelling that input reopens the same options. Previews are appended to the select title, and multi-select starts directly in a plain input. Pi carries no relationship between these dialogs. The adapter recognizes the fallback's dialog shape and annotates the link so the inbox can keep focus without conflating the requests.
- Pi's session JSONL is an append-ordered **tree**, not an ordered transcript. Hydration must follow the current leaf's parents; `get_entries` with `since` returns an exclusive suffix by append order, which can include other branches. A forgotten or missing anchor is not evidence that a different session is now authoritative.
- Pi 1.6's `get_available_models` returns the available catalogue, not the session's scoped selection. Demi's `/model` picker reads the target RPC session's public `ExtensionContext.scopedModels`: Pi resolves `--models` or `enabledModels` at launch. Pi treats an empty scope as unrestricted; Demi instead shows no choices and tells the owner to configure scope in Pi. The picker is not a policy on which models Pi or the explicit `demi model` CLI may use. Demi does not edit Pi's scope.
- Pi extension `sendMessage` returns before acceptance. The matching custom `message_end` hook runs before the session append, not after a durable write. Don't treat a successful call or event as exactly-once delivery.
- In Pi 1.4.0 a plain tool allowlist also filtered extension tools; `-name` modifiers affected built-ins, not extension tools. Use `--exclude-tools` to exclude extension tools. In that version `--append-system-prompt` overrode `APPEND_SYSTEM.md` discovery, so Demi uses an extension section alongside normal discovery.

Recheck the installed Pi package's RPC, session-format, extension and CLI docs and its implementation when changing a pin. The [recorded inputs](../fixtures/pi/README.md) are Pi 1.2.0; the [supplemental fixtures](../crates/demi-adapters/tests/fixtures/README.md) are crafted, and the [bridge SDK journeys](../bridge/README.md) exercise Pi 1.6.0 offline. These are evidence for the named inputs, not a version support matrix.

## Opt-in native panels

Stock Pi RPC offers plain status and line widgets plus a small set of standard dialogs. It does not serialize `ctx.ui.custom` factories or `setWidget` factories, and `get_commands` is an invocation catalogue, not a management view. [Native panels](PANELS.md) are a separate, additive bridge protocol for extensions opting in inside the selected live writer. Pi 1.7’s extension API `getCommands()` and RPC `get_commands` expose the resolved `invocationName` (`name:1`, `name:2` for collisions). The bridge checks the exact invocation and `sourceInfo.path` in-process; no source path is part of the panel wire protocol. Use exclusive attach for an unmodified interactive manager.

## MCP extension

Demi's MCP selection expects the owner's Pi `mcp` extension convention, not Pi's built-in MCP CLI. An explicit list passes `--mcp` with comma-separated names; an empty argument means none. For inherit, the bridge snapshots environment from providers registered under `Symbol.for("pi-extensions.subagent.environment-providers.v1")`; the extension's `PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT` communicates enabled server names and config identities, not credentials. Demi doesn't invent the parent's MCP state when no provider supplies it.

The catalog reads the Pi agent directory's `mcp.json` and `.mcp.json` in the requested working directory (project wins for a matching name); cataloging doesn't connect to servers. Use the same extension when resuming or attaching. A loadout initializes the extension, not a deny policy on what the agent may access.

## jj

`jj root` identifies the working copy, not the shared store. A linked workspace's `.jj/repo` is a pointer to the owning repo directory; resolve it before comparing repo identity. Check jj's layout if upgrading; don't substitute a remote URL or checkout path. Rewriting a working-copy commit from another workspace can make the copy stale. In jj 0.47.1, a normal command that snapshots the working copy honors `snapshot.auto-update-stale = true` and uses the same recovery as `jj workspace update-stale`. Neither a query with `--ignore-working-copy` nor a command with `snapshot.auto-update-stale=false` performs this automatic recovery. Demi uses the latter override even when the owner's setting is enabled. Recovery can save unsnapshotted edits in a separate, possibly divergent commit; it does not apply them to the fresh working copy.

## Terminal integrations

- zmx resolves `attach` in the invoking session if it inherits `ZMX_SESSION`. Use a private `ZMX_DIR` and unset `ZMX_SESSION`. A client returning or a name disappearing is not positive Pi exit proof; zmx 0.8.1's `wait` could lose the command's exit status. See the [attach contract](../crates/demi-daemon/ATTACH.md).
- For inline graphics Demi uses [kitty Unicode placeholders](https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders) so diagrams use the same layout and hit-testing as text. The terminal or multiplexer actually answering the probe determines support. A slow or nonresponsive probe can briefly delay input at startup. Fall back to text rather than inferring support from the terminal name alone. Remote clipboard via OSC 52 likewise depends on the receiving terminal.
