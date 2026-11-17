# Reference: external facts Demi depends on

Recorded facts with evidence; design decisions live in [DESIGN.md](DESIGN.md). Harness facts were checked 2026-10-22/23, the S5b crate survey 2026-10-24, and the Pi facts re-checked statically against Pi 1.4.0 on 2026-10-30 (M2-01). When a harness version changes, re-check them and rerun the codec fixtures. **[L]** marks a live observation from S3/S4, the recorded trust follow-up, the owner's Linux dogfood run (2026-10-30, Pi 1.4.0, zmx 0.8.1), or the isolated M2-03 extension probe below. The dogfood only shows that Demi's M1 Pi path (dispatch, steer, `ask_user_question` dialogs, attach and hydration, interrupt, crash and resume) works end to end on 1.4.0; it checked no field shapes.

## ntfy publishing (documentation check, 2026-11-08)

**[D]** Official [publishing documentation](https://docs.ntfy.sh/publish/), checked for the phone-push implementation (no live publication): curl POST accepts the plain message body; `Title` is an alias of `X-Title`, and `Tags` is an alias of `X-Tags`. Comma-separated emoji shortcode tags (e.g. `question`, `warning`, `white_check_mark`) are expanded to emojis. `Priority: 3` is explicit normal/default priority (1=min, 2=low, 4=high, 5=max). Topic names allow 1–64 ASCII letters, numbers, underscores and dashes. Demi uses only title, plain-text body, emoji tag and normal priority; it does not send Markdown headers/content types, icons, click/actions, attachments or other advanced features. The official [iOS instant-notification configuration](https://docs.ntfy.sh/config/#ios-instant-notifications) requires a self-hosted server to set `upstream-base-url: https://ntfy.sh`, with a `base-url` matching the iOS app's server URL. This forwards a message-id poll request for APNs wake-up; without it iOS delivery can be substantially delayed. iOS app/server delivery and self-hosted iOS forwarding have not been tested.

## Pi RPC (Pi 1.4.0)

Baseline: the installed Pi 1.4.0 package (`@earendil-works/pi-coding-agent`; paths below are relative to it), read statically: `docs/{rpc,rpc-commands,rpc-extension-ui,json,message-types,session-format,extensions,cli,slash-commands,settings,mcp}.md`, `dist/modes/rpc/{rpc-mode.js,rpc-types.d.ts}`, `dist/core/agent-session.{js,d.ts}`, `dist/core/extensions/types.d.ts`, `dist/main.js`, and `CHANGELOG.md` 1.2.0 → 1.4.0 (no RPC protocol entries). **[L]** without a note is S3 on Pi 1.2.0 (model `openai-codex/gpt-6-luna`, thinking minimal; see Spike findings); the `fixtures/pi/` recordings are 1.2.0 too.

**1.4.0 re-check (static; not a package-to-package diff because no installed 1.2.0 package was available).** The installed 1.4.0 package's docs, declarations, distribution JS and CHANGELOG were checked against the facts previously recorded from 1.2.0 and its fixtures; the listed wire shapes remain consistent with that baseline: framing, stdout/stderr split and `id` echo; the launch and attach flags Demi passes (`--mode rpc --session <file> --session-dir <dir>`, `--model`, `--thinking`); the `--session` path rule (an argument containing `/` or ending `.jsonl` is opened as exactly that path, `dist/main.js` `resolveSessionPath`); every command Demi sends (`prompt{message, streamingBehavior}`, `abort`, `clear_queue`, `get_state`, `get_session_stats`, `get_entries{since}`, `compact{customInstructions}`, `set_model{provider, modelId}`, `set_thinking_level{level}`, `get_commands`, `extension_ui_response{value|confirmed|cancelled}`) and its response; every record Demi decodes (`agent_start`, `agent_settled{aborted}`, `message_start/update/end`, `text_delta`/`thinking_delta`/`toolcall_start{id, toolName}`/`toolcall_end{toolCall}`, `tool_execution_start/update/end`, `compaction_start{reason}`/`compaction_end{result, aborted, willRetry, errorMessage?}`, `auto_retry_start{errorMessage}`/`auto_retry_end{success, finalError?}`, `extension_error`, `session_info_changed{name}`, `extension_ui_request` and its select/confirm/input/editor/notify/setStatus/setWidget fields, `response`); session format v3 and entry shapes; built-in tool arguments (`edit{path, edits[{oldText, newText}]}`, `write{path, content}`, `read{path, offset?, limit?}`, `bash{command}`); `session_start`/`session_shutdown`; cache-warming default. No adapter behavior/schema change was needed. Changes and new facts are marked **1.4.0** in place below.

**Transport**
- `pi --mode rpc [--session <path|id>] [--session-dir <dir>] [--model …] [--name …]` runs a long-lived child process.
- stdin carries commands. stdout carries responses, events and extension UI requests. stderr carries diagnostics only.
- The stream is strict JSONL: split **only on LF**, never on U+2028/2029 (Node's `readline` gets this wrong).
- Read stdout continuously, because Pi honours backpressure and stalls.
- Closing stdin means an orderly shutdown (rc 0 within 0.2 s, even with a dialog pending [L]).
- Commands take an optional `id`, and the response echoes it. Events carry no id, except `bash_execution_update`.
- **1.4.0 static, M2-04 review correction:** `rpc-mode.js` passes `prompt` message, images, streaming behavior, `source:"rpc"` and receipt callback to `session.prompt`; it does not forward command `_meta`. User `message_end` is not an echo of command metadata. Demi correlates its logged origin only within the adapter; no live metadata-passthrough evidence is claimed.

**Session path** [L]
- `--session /x/new/agent.jsonl` uses **exactly that path**, even when neither the file nor its directory exists; `get_state.sessionFile` echoes it at once. When the file exists, Pi takes its `cwd` from the session header (1.4.0 `dist/core/session-manager.js` `open`).
- The file is written **lazily**: nothing exists after `get_state`, or after closing without a prompt. It appears (header, `model_change`, `thinking_level_change`, system and user messages, with the parent dir created) when the first prompt's user `message_end` arrives. After that, entries are appended as each completes.
- Before the first prompt, `sessionId` is random per launch; reopening the path after a turn keeps the header id.
- `--session-dir D --session-id <id>` names the file `D/<ISO-ts>_<id>.jsonl`, so the path isn't predictable before `get_state`. `--session-id` can't be combined with `--session`.

**Commands**

| Need | Command |
|---|---|
| Work | `prompt {message, images?, streamingBehavior?}` → `data.disposition` ∈ started / queued / handled. **Busy without `streamingBehavior`** → `success:false`, "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp')…". `"followUp"` queues a follow-up; **any other non-empty value (even `"now"`) is steer**. Idle: ignored, disposition `started`. A manual `compact` first aborts an active run; it does not continue the interrupted turn. The aborted run settles before manual compaction starts, and queued follow-ups remain pending. [L] / 1.4.0 static (`agent-session.js` `compact()`) |
| Steer / queue | `steer {message}`, `follow_up {message}`. **Idle:** both return `queued` and **don't start a run**. The next `prompt` starts a run whose first model call receives the prompt *and* the queued steers together, so there is one reply, to the last steer (`pi-rpc-queue-abort`: prompt P1 plus steer S1 got only "S1"); each queued follow-up then gets its own turn and reply. **Busy:** steers go after the current tool batch, one per turn (`steeringMode: one-at-a-time`), then follow-ups one per turn. [L] |
| Interrupt | `abort`: the bash tool ends at once ("Command aborted", `isError`); the assistant message ends `stopReason:"error"`, `errorMessage:"This operation was aborted"`; then `agent_end`, `agent_settled{aborted:true}`, and only then the `abort` response (about 8 ms). **Queued follow-ups are not run**: they stay pending and go out with the next prompt. (Pi's `docs/rpc-commands.md`, 1.2.0 and 1.4.0, says the opposite; 1.4.0 `AgentSession.abort()` sets an abort flag that ends the run loop before queued work, which matches S3. Demi sends `clear_queue` first, so it doesn't matter.) **1.4.0:** an aborted model request ends `stopReason:"aborted"` (`node_modules/@earendil-works/pi-agent-core/dist/agent.js`, `pi-ai/dist/api/*`), so an interrupt may show `"aborted"` instead of S3's `"error"`; the codec keys on `agent_settled{aborted}` and handles both, but which one 1.4.0 emits for Demi's interrupt is unverified. `clear_queue` returns `{steering:[…], followUp:[…]}` (texts) and emits an empty `queue_update`. [L] |
| State | `get_state` → model, thinkingLevel, isStreaming, isCompacting, sessionFile, sessionId, sessionName, messageCount, pendingMessageCount (works mid-turn [L]) |
| Stats | `get_session_stats` → tokens {input, output, cacheRead, cacheWrite, total}, cost, `contextUsage {tokens, contextWindow, percent}`. Answers mid-turn in about 1 ms, with `contextUsage` present. [L] **1.4.0** (static, corrects "null after compaction"): `contextUsage` is omitted with no model or window; right after compaction only `tokens` and `percent` are null (`dist/core/extensions/types.d.ts` `ContextUsage`). The codec tolerates both. |
| History | `get_messages`, `get_entries`, `get_tree`, `get_last_assistant_text` |
| Context | `compact {customInstructions?}` (manual compaction aborts an active turn and does not continue it), `set_auto_compaction`, `set_auto_retry` |
| Model | `set_model`, `get_available_models`, `set_thinking_level` |
| Commands | `get_commands` → extension commands, prompt templates and skills (15 with the owner's defaults, 7 with `--no-extensions` [L]). Run one with `prompt "/name"`. Built-in TUI commands are unavailable. |
| Session | `new_session {parentSession?}`, `switch_session`, `fork`, `clone`, `set_session_name`, `export_html` |

**Entry hydration** (static re-check of the previously recorded Pi 1.2.0 behavior against installed Pi 1.4.0 docs/source; consistent with the 1.2.0 record and fixtures, not a package-to-package diff. The dogfood attach used it on 1.4.0 [L]):
- `get_entries{since?: string}` → `{entries: SessionEntry[], leafId: string|null}`. Entries exclude the header and keep append order, including abandoned branches and pre-compaction messages; `leafId` is independent of that order.
- `since` is exclusive (`slice(index + 1)`); an unknown id fails with `Entry not found: <id>`, never falling back to all entries. There is no `limit` or reverse query.
- `getBranch()` walks raw `parentId`s to the root; context projection is a different API honoring compaction and `context_edit`. A raw compaction entry (`summary`, `firstKeptEntryId`, `tokensBefore`) deletes no history.
- Entry timestamps are ISO strings; nested message timestamps are Unix ms.
- Every append moves the leaf to the new entry, and loading a session sets it to the last entry. Navigation alone (`branch`/`resetLeaf`, `/tree`) is not saved.

**Events**
- `message_update`, whose `assistantMessageEvent` carries `text_delta`, `thinking_delta`, `toolcall_delta`, and so on.
- Tool execution start, update and end.
- `queue_update{steering[], followUp[]}` on every queue change, with the full queue text [L].
- `compaction_start` and `compaction_end`. Retry events.
- `agent_end{messages, willRetry}` carries the run's messages, system message included (12 KB for a 6-message run) [L].
- `agent_settled{aborted}`: Pi won't continue on its own. In every S3 run it arrived in the same millisecond as `agent_end`; no retry or compaction case separated them [L]. Statically, retries and compaction recovery start further low-level runs (more `agent_end`s) before the one `agent_settled` (`dist/core/agent-session.js` `_startRun`).
- **Retry** (1.4.0 static; M2-13 relies on it; `dist/core/agent-session.js` `_handlePostAgentRun`/`_prepareRetry`, `node_modules/@earendil-works/pi-ai/dist/utils/retry.js`): each scheduled retry emits `auto_retry_start{attempt, maxAttempts, delayMs, errorMessage}`; a successful response emits `auto_retry_end{success:true, attempt}`. A final failure **after at least one retry** runs assistant `message_end{stopReason:"error", errorMessage}` → `agent_end{willRetry:false}` → `auto_retry_end{success:false, attempt, finalError}` (= that `errorMessage`) → `agent_settled{aborted:false}`. Retry classification is string-pattern based, with non-retryable patterns checked first. The retryable patterns include `rate.?limit`, `too many requests`, standalone status codes `429`, `500`, `502`, `503`, `504`, `520`, `524` (not every 5xx), `overloaded`, `ResourceExhausted`, network and timeout wording. A message containing one of these patterns can be retried even if it describes a usage limit, unless it also matches a non-retryable pattern. **Not retried, so no `auto_retry_*`:** context overflow (handled by compaction), retry disabled, errors matching no retryable pattern, and explicit non-retryable strings including `insufficient_quota`, `quota exceeded`, `out of budget`, `billing`, `Monthly usage limit reached`, `available balance`, OpenCode `GoUsageLimitError`/`FreeUsageLimitError`, ChatGPT `subscription_sharing_usage_limit_exceeded` and (new in 1.4.0) `subscription_sharing_workplace_individual_usage_limit_exceeded`. These arrive as the assistant error plus `agent_settled{aborted:false}`. Thus only matching those explicit strings or otherwise matching no retryable pattern guarantees no retry; do not generalize this to all usage/quota messages. OpenAI Codex rewrites every 429 response (including `rate_limit_exceeded`) to wording such as `You have hit your ChatGPT usage limit (<plan> plan). Try again in ~N min.`; that text matches neither retry regex, and `retry.provider.maxRetries` defaults to 0. An abort during **backoff sleep** emits `auto_retry_end{success:false, finalError:"Retry cancelled"}`. Aborting while a retry request is streaming can instead emit assistant `stopReason:"aborted"` and `auto_retry_end{success:true}`; `agent_settled{aborted:true}` is the authority for the interrupted outcome. M2-13 now holds these errors until settle and reports an exhausted retry once (fake-harness tests, not a live failure probe).
- **Nested tool calls** (static; since 0.99, unrecorded until now): tools that call `ctx.executeTool()` (built-in `codemode`, off by default) emit `tool_execution_*` with `parentToolCallId` and `toolCallId` `<parent>/<n>`, with no assistant `toolCall` and no transcript entry. Demi shows them as top-level tool rows. `tool_execution_end` also carries `durationMs` (ignored).
- `entry_appended`.
- A session's first run emits a `message_end` with `role:"system"` (the system prompt sections) [L]. Statically, later prompt or tool changes are also persisted as `role:"system"` messages that patch `sections`/`toolsAdded`/`toolsRemoved` (`docs/session-format.md`); the codec and hydration hide every system message.
- **Extension-side only** (seen by an extension, not on RPC stdout): `session_start{reason: startup|reload|new|resume|fork, previousSessionFile?}` and `session_shutdown{reason: quit|reload|new|resume|fork, targetSessionFile?}` on every session switch (Pi 1.2.0 `extensions/types.d.ts`). `session_start` has **no** `sessionFile` field: an extension reads the active file from `ctx.sessionManager.getSessionFile()`; `/clone` reports `fork` [L]. `resume` and the `/fork` command weren't exercised live.

**Extension UI sub-protocol**
- `extension_ui_request {id, method, …}`. The methods `select`, `confirm`, `input` and `editor` expect an `extension_ui_response {id, …}`. No request carried a `timeout` [L].
- **Cancel:** the only way is `{"type":"extension_ui_response","id":…,"cancelled":true}` [L]. `abort` does **not** cancel a dialog whose tool passes no `signal` (rpiv-ask-user-question doesn't): the tool stays blocked, `isStreaming` stays true and the `abort` response never arrives (20 s observed). After `cancelled:true`, the tool returns "User declined to answer questions", then `agent_settled{aborted:true}`, then the abort response. A dialog that does take a `signal` should resolve to its default on abort, with no event (code reading).
- There is no "request closed" event; Pi drops ended dialogs silently. Responses to unknown or resolved ids are ignored with no record [L].
- Closing stdin with a dialog pending: Pi exits rc 0 in 0.02–0.18 s, and the session ends with an assistant `toolUse` that has **no tool result**; Pi reopens the file fine [L].
- `notify`, `setStatus`, `setWidget`, `setTitle` and `set_editor_text` are fire-and-forget. A `setStatus` with no `statusText` means clear [L].
- `custom()` returns `undefined`, and footer, header and editor replacement are no-ops.
- Under RPC, `ctx.mode === "rpc"` and `ctx.hasUI === true`.

**Sessions**
- A session is a JSONL tree (`id`/`parentId`) with a header that holds `cwd` and an optional `parentSession`.
- Entries are appended when they complete, so tailing the file gives message granularity only.
- The default location is `~/.pi/agent/sessions/<encoded cwd>/`. With `--session-dir D`, `/clone` writes `D/<ts>_<uuid>.jsonl` at once (header `parentSession` = the old file; the TUI prints only "Cloned to new session"), and `/new` switches to a new file in D that appears only after its first message [L].
- Pi documents no session lock.

**Cache warming** (`cache-warmer.js`; S3 code reading plus a 330 s idle measurement)
- Setting `cacheWarming: "off"|"streaming"|"idle"`, **default `"streaming"`**, global only (`~/.pi/agent/settings.json` or `PI_CODING_AGENT_DIR`). In `streaming` mode the warmer stops at `agent_settled`, so **idle warming never happens by default**. The owner's settings don't set it.
- Only models with `promptCache.{short,long}` are eligible; in the bundled catalog only `anthropic.json` declares it. `idle` mode is capped at 30 minutes and needs ≥ $0.05 expected savings.
- Per process, an extension can veto with `{action:"stop"}` from `cache_warming_decision`. There is no CLI flag; `PI_CACHE_RETENTION` only selects `long`.
- Measured [L]: one turn, then 330 s idle → 0 stdout records, 0 `usage` entries, stats unchanged.

**Memory and startup** [L] (S3, Pi 1.2.0; pi process tree after 15 s idle)

| Launch | Ready (`get_state`) | Idle RSS |
|---|---|---|
| owner's default extensions | 2.40 s | 164.5 MiB |
| `--no-extensions` | 1.64 s | 105.8 MiB |
| `--no-extensions -e rpiv-ask-user-question` | 1.98 s | 113.6 MiB |

**Not available** (still true in 1.4.0; 1.2.0 removed the unreleased experimental server/client stack)
- Attaching a TUI to a running RPC process.
- Any transport other than stdio.
- A flag to disable a single extension. `--no-extensions` (which also drops the built-ins `builtin:mcp`, `builtin:llama.cpp`, `builtin:codemode` and `builtin:tool-search`) plus an explicit `--extension` list is the only option; the `extensions` setting can exclude one (`"-builtin:mcp"`).

**Built-in MCP** (record only; Demi uses the owner's `mcp` extension; `docs/{mcp,cli}.md`). Pi 1.4.0 ships MCP as `builtin:mcp`: servers in `~/.pi/agent/mcp.json` and, for trusted projects, `.pi/mcp.json`; `pi mcp add|remove|list|login|logout`. Per process: `--no-mcp`; `--tools …,'mcp__<server>__*'` (once an entry starts with `mcp__`, `--tools` also filters MCP tools; whether unselected servers still connect wasn't checked); `--exclude-tools 'mcp__*'`; `pi.registerMcpServer()`. An extension that registers `/mcp` replaces built-in MCP (Pi then reads no `mcp.json`); the owner's `mcp` extension registers `/mcp`.

### Pi extension API (1.4.0, static)

What M2's bridge, launch flags and slash commands rely on; from `docs/{extensions,cli,rpc-commands,slash-commands}.md`, `dist/core/extensions/{types.d.ts,loader.js,virtual-modules.js}`, `dist/core/agent-session.js`, `dist/main.js`. Nothing here was run.

**Loading**
- `-e`/`--extension <path>` (repeatable) loads a `.ts`/`.js` file or directory through jiti (`moduleCache:false`): no build step. Plain `pi` loads only discovered and configured extensions.
- Runtime is Node ≥ 22.19 (`package.json` `engines`; `dist/bundle/cli.js` is `#!/usr/bin/env node`; a Bun-compiled binary exists, but the owner's mise install is Node), so `node:net` unix sockets are available.
- Imports the host provides (no npm dependencies needed): `typebox` (alias `@sinclair/typebox`), `@earendil-works/pi-ai`, `@earendil-works/pi-coding-agent`, `@earendil-works/pi-tui`, `@earendil-works/pi-agent-core`.
- The factory may be async. Docs: open no sockets or timers in it (some invocations load extensions without a session); start them in `session_start` and close them in an idempotent `session_shutdown`.
- **Noninteractive startup errors exit 1** (including RPC; `dist/main.js`; `dist/core/resource-loader.js` `addExtensionConflictDiagnostics`; `dist/core/agent-session-services.js` `applyExtensionFlagValues`). Causes include a missing or throwing `--extension` path; a tool or flag name registered by two extensions; an unregistered long `--flag` or unknown short option; mixed plain and `+name`/`-name` entries in `--tools`; an unresolved or still-ambiguous fuzzy `--model`; an RPC session whose stored header cwd no longer exists; or no model available/selected. A duplicate extension **command** name is not a startup error; `get_commands` returns disambiguated names such as `name:1`, `name:2`.

**API** (`ExtensionAPI`)
- `registerTool({name, label, description, parameters /*TypeBox*/, execute(toolCallId, params, signal, onUpdate, ctx), promptSnippet?, promptGuidelines?, exposure?, defaultActive?, executionMode?, outputSchema?, renderCall?, renderResult?})`. `execute` returns `{content, details, structuredContent?, isError?}`; throwing gives a failed result. The renderers run only in the TUI and HTML export.
- `sendMessage({customType, content, display, details?}, {triggerTurn?, deliverAs?: "steer"|"followUp"|"nextTurn"})`, stored as a `custom_message` entry (role `custom`):
  - busy: queued as a steer (default) or follow-up, or with `triggerTurn:false` appended after the current turn;
  - idle with `triggerTurn`: starts a run (`before_agent_start` gets `messageType:"custom"`); idle without it: appended, no turn;
  - `nextTurn`: held for the next run.
  - **M2-05 static acceptance check (1.4.0):** `ExtensionAPI.sendMessage` returns `void`; `agent-session.js` `runner.bindCore` calls async `sendCustomMessage(...).catch(emitError)`, so returning is not an acceptance receipt. With `triggerTurn:true, deliverAs:"followUp"`, idle starts a run and busy queues a follow-up; `triggerTurn:false` while busy only defers an append. The matching custom `message_end` is observable once the message is processed. `_handleAgentEvent` awaits extension hooks **before** appending that custom message to the session: this is acceptance, not durable persistence. Demi's bridge acknowledges at that event, not the void API return. Checked by installed declarations/source plus mocked API tests; not a live Pi delivery probe.
  Demi shows `display:true` entries when hydrating but ignores a live `role:"custom"` `message_end`.
- `sendUserMessage(content, {deliverAs?: "steer"|"followUp", expandPromptTemplates?})` always triggers a turn; `deliverAs` is required while busy, including while a run starts.
- `registerFlag(name, {type: "boolean"|"string", default?, description?})` and `getFlag(name)`: long options only.
- `registerCommand(name, {description?, getArgumentCompletions?, handler(args, ctx)})` lists the command in `get_commands` with `source:"extension"`.
- Events (`pi.on`): `session_start{reason: startup|reload|new|resume|fork, previousSessionFile?}`; `session_shutdown{reason: quit|reload|new|resume|fork, targetSessionFile?}`, also on stdin EOF (`dispose()`), SIGTERM and SIGHUP; `agent_end{messages}`; `agent_settled{aborted}`; `before_agent_start`, `turn_end`, `tool_call`, `input` and more.
- `before_agent_start` exposes mutable `systemPromptOptions` with structured `sections`; in-place section changes are seen by later handlers. Returning `systemPrompt` or setting `forceSystemPrompt` replaces the whole prompt, so Demi's director extension adds a section instead. Static check only (Pi 1.4.0 `docs/extensions.md`, `dist/core/extensions/types.d.ts`); no live run.
- `ctx`: `mode` (`tui|rpc|json|print`), `hasUI`, `cwd`, `sessionManager.getSessionFile()`, `isIdle()`, `getContextUsage()`, `compact()`, `shutdown()`.

**CLI flags**
- `--append-system-prompt <text|path>` (repeatable; an existing file's contents are used) and `--system-prompt <text|path>` (replaces the prompt). In 1.4.0, supplying `--append-system-prompt` overrides discovery of the user's/project `APPEND_SYSTEM.md`; it does not automatically include that discovered file, so callers adding an addendum must preserve/combine it explicitly. Demi passes neither flag.
- `--model <pattern>`: `provider/id` or a fuzzy match, optional `:<thinking>`. Since 1.3.0, when several providers match, Pi takes the one with credentials and otherwise reports the ambiguity, so dispatches should say `provider/id`.
- `--thinking off|minimal|low|medium|high|xhigh|max`, clamped to the model.
- `--tools <list>`: a plain-name list is an allowlist of built-in, **extension** and custom tools (`*` patterns) and filters out extension tools it does not name. A modifier-only list of `+name`/`-name` entries instead modifies the default selection; the two forms cannot be mixed (mixing is a startup error). Pass modifier-only lists unchanged; append bridge tool names only to plain allowlists. Since 1.3.0 a resumed session restores recorded active tools unless an explicit tool selection overrides them; Pi 1.4.0 additionally activates extension tools a branch never added or removed, unless they registered `defaultActive:false` (changelog #11062). Tool selections still need to be passed on each launch/relaunch. Also `--exclude-tools`, `--no-tools`, `--no-builtin-tools`, `--no-extensions`. **Modifiers don't reach extension tools** (2026-11-05, Pi 1.4.0, temporary HOME, no prompt or provider; a probe extension read `getActiveTools()` after `session_start` with the owner's `subagent` extension loaded): defaults were `read,bash,edit,write,subagent`; `--tools -read` removed `read`, `--tools +grep` added `grep`, but `--tools -subagent` left `subagent` active; a plain allowlist `read,bash` removed it. `--exclude-tools subagent` removed it, and an unknown name in `--exclude-tools` or a `-name` modifier started normally (exit 0). [L]

**RPC for M2-15** (`docs/rpc-commands.md`, `dist/modes/rpc/rpc-types.d.ts`)

| Command | Response `data` |
|---|---|
| `get_commands` | `{commands:[{name, description?, source: extension\|prompt\|skill, sourceInfo:{path, source, scope: user\|project\|temporary, origin: top-level\|package, baseDir?}}]}`; skills are `skill:<name>`. Duplicate extension commands are disambiguated as invocation names like `name:1`, `name:2` (no startup failure). Built-in-extension commands are listed too (`/llama`, `/mcp` of `builtin:mcp`; `sourceInfo.path` `builtin:<name>`); under RPC `/llama` only notifies "available in interactive mode". Interactive built-ins are not listed. |
| `get_available_models` | `{models: Model[]}`, Model = `{id, name, api, provider, baseUrl, reasoning, input, contextWindow, maxTokens, cost}` |
| `set_model{provider, modelId}` | the Model; unknown → `Model not found: <provider>/<id>` |
| `cycle_model` / `cycle_thinking_level` | `{model, thinkingLevel, isScoped}` / `{level}`, or `null` |
| `set_thinking_level{level}`, `set_session_name{name}` | none (level clamped; an empty name fails) |
| `get_available_thinking_levels` | `{levels}` |
| `compact{customInstructions?}` | after it finishes: `{summary, firstKeptEntryId, tokensBefore, estimatedTokensAfter, usage?, details}`, with `compaction_start{reason:"manual"}`/`compaction_end` events. While a manual compaction runs, `prompt` fails ("Cannot submit a prompt while compaction is in progress…"); automatic compaction doesn't block it. |
| `get_session_stats` | as in Commands, plus `sessionFile, sessionId, userMessages, assistantMessages, toolCalls, toolResults, totalMessages` |
| `export_html{outputPath?}` | `{path}` (HTML only; the TUI's `/export` can also write JSONL) |
| `get_last_assistant_text` | `{text}` or `{text:null}` |
| `bash{command, excludeFromContext?}` | `{output, exitCode, cancelled, truncated, fullOutputPath?}`; streams `bash_execution_update{id, delta}`; the output reaches the model with the next prompt |

- **`prompt` disposition:** `started` (a run was accepted), `queued` (busy, queued as steer or follow-up), `handled` (an extension command or an `input` handler consumed this submitted prompt; no run was started for this prompt). A command may start its own run with `pi.sendMessage(..., {triggerTurn:true})` or `sendUserMessage`; those runs emit the ordinary `agent_start`/`agent_settled` events and must still be tracked. For a command, the response comes after its handler returns; a throwing handler emits `extension_error{extensionPath:"command:<name>", event:"command"}` and still answers `handled`. Extension commands run even while streaming.
- `prompt` dispatches only extension commands, `/skill:` and templates: a built-in name such as `/compact` reaches the model as text.
- Interactive-only built-ins (`docs/slash-commands.md`): `/settings`, `/scoped-models`, `/login`, `/logout`, `/new`, `/resume`, `/tree`, `/fork`, `/clone`, `/import`, `/share`, `/bug`, `/trust`, `/reload`, `/hotkeys`, `/changelog`, `/quit`, and `/llama` (a built-in extension). RPC equivalents exist for `/model`, `/thinking`, `/name`, `/session`, `/compact`, `/export` (HTML) and `/copy`. M2-15's refusal list lacks `/bug` and `/llama`.

## M2-03 live extension probe (owner) [L]

On 2026-10-30, with Pi 1.4.0 and Node 26.12.1, loaded the exact content-addressed extension installed by the adapter. The command was `pi --mode rpc --session <temporary>/probe.jsonl --session-dir <temporary> --extension <XDG_DATA_HOME>/demi/bridge/<sha256>/index.ts`; stdin contained only `get_state` and `get_commands` RPC records, then EOF. `HOME`, all XDG directories, and `PI_CODING_AGENT_DIR` pointed inside the temporary probe home; `DEMI_SOCKET` pointed to a test Unix socket and `DEMI_AGENT_ID` to a test identity. There were no credentials, prompt, provider call, or real Demi daemon. Pi exited successfully; both RPC commands completed and the socket captured the expected bridge `hello` with client `bridge`, protocol version 4, and the probe agent id. `get_commands` listed no commands, as expected: M2-03 registers no tools or commands. Repeating the RPC invocation with both Demi variables absent made no socket connection. This verifies Pi loads and runs the extension and that it performs its hello transport; it does not exercise daemon RPC methods beyond `hello`, a provider, tools, or owner workflow.

## Owner's Pi extensions (`~/code/pi-extensions`, about 20k lines of TS, against Pi 1.2.0)

| Extension | Headless under Demi | Demi uses it as |
|---|---|---|
| **subagent** (`/vibe`) | Works, but nests a second orchestrator | **The prototype.** Tools `subagent`, `subagent_send`, `subagent_wait`, `subagent_list`, `subagent_kill`. Results are pushed to the director, capped at 16 KiB. Cache warming is off for idle workers. No replay on restart. Agent files `~/.pi/agent/agents/*.md` become its subagent definitions. `rpc.ts` hardening: LF-only, an 8 MiB record cap, skip huge `agent_end`, a stderr tail, TERM→KILL. `fake-rpc.ts` is the model for the fake harness. `environment.ts` holds the env-provider registry. |
| **mcp** | Works. The `/mcp` panel is `custom()`, so it is TUI-only. Emits an empty `setStatus{statusKey:"mcp"}` at startup and after tool calls [L]. The M2-09 `--mcp` selection and child handoff are covered by mocked host/config tests; no live Pi session, server connection, or OAuth flow was used. | One `mcp` proxy tool. Servers are off by default. The string flag `--mcp <names>` selects an exact comma-separated set; empty selects none. Explicit values override saved state and inherited snapshots on `session_start`. Children receive `PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT = {version:1, servers:[{name, identity}]}` (no credentials); child config identity is validated against its own config, including across repositories. `identity = sha256(JSON.stringify([command,args,env,cwd,url,headers,auth]))[:16]`, which depends on key order; porting it would need `serde_json/preserve_order`. Catalog: `~/.pi/agent/mcp.json` plus `<cwd>/.mcp.json` (the project wins). |
| **helix-mode** | Irrelevant | About 1.9k lines subclassing Pi's `CustomEditor`. Historical UX reference for Normal/Insert/Select, `gw` labels, search and tool-row navigation; real Helix, not this best-effort extension's quirks, is authoritative for `demi-editor` (owner). |
| **rpiv-ask-user-question** (third party) | Works through `rpc-fallback.ts`, as sequential select/input dialogs [L]: select options read `"1. red — Choose red."` plus `"3. Type something."` (which opens an input titled `…\n\nType your answer:`); multi-select becomes an input with numbered options in the title and placeholder `"1,3"`. The tool result's `details.answers[]` holds `kind` option/custom/multi. Lost: previews, real multi-select and tabbed review. Prints one stderr warning about `typebox` peerDependencies (Pi 1.4.0 words it as host-provided packages needing a `"*"` peerDependencies range). Its dialog passes no abort `signal`. | Becomes a sequence of inbox requests. |
| **builtin-rows**, `shared/tool-row.ts` | Renderers don't run headless | The compact row style: `name <state> <params…> → <summary>`, expanded on demand. |
| **todo** | The widget arrives as `setWidget` | A widget in the agent view. |
| **notify** | Skips itself outside the TUI | Superseded by Demi notifications. |
| **pane-control** | Breaks with no terminal. It reads inherited `KITTY_*` env; in S3 it printed "kitten @ ls did not respond" only in the TUI, and nothing headless [L]. | Left alone (owner); harmless headless. |
| **plannotator** | Probably opens a browser (unverified) | Surface "opened a browser" as a notice. |
| **copy-response** | The clipboard is on the daemon host | Copy from the Demi TUI instead. |
| **claude-marketplace** | Sync works; its panel doesn't | Skills reach both harnesses the same way. |
| **improved-footer**, **prompt-stash** | No-op / TUI-only (`prompt-stash` emits one empty `setStatus` [L]) | Data shown in the Demi row; a pattern for the editor. |
| scoped-tools, web-access, model-query, review-model-selector, gateway, no-git-for-jj | Work | — (`demi-bridge` may import `model-query` and `tool-row.ts`) |

## Claude Code headless (v2.1.310)

Evidence markers:
- **[H]** `--help`;
- **[B]** Zod schemas in the binary (`strings`);
- **[P]** a local control-only probe (`--bare`, no model call, v2.1.309);
- **[L]** S4, live (see Spike findings; recordings in `fixtures/claude/`): `claude -p` with the stream flags below, `--model haiku --effort low`, subscription OAuth, the owner's normal `~/.claude` config, disposable git repos under `/tmp/demi-s4-*`;
- **[D]** the official docs;
- **[S]** the Python SDK source;
- **[I]** inferred.

Sources: [headless](https://code.claude.com/docs/en/headless), [TS SDK](https://code.claude.com/docs/en/agent-sdk/typescript), [user input](https://code.claude.com/docs/en/agent-sdk/user-input), [streaming input](https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode), [sessions](https://code.claude.com/docs/en/sessions), [hooks](https://code.claude.com/docs/en/hooks), [agent view](https://code.claude.com/docs/en/agent-view), [mcp](https://code.claude.com/docs/en/mcp), [legal](https://code.claude.com/docs/en/legal-and-compliance), [auth](https://code.claude.com/docs/en/authentication), and the Python SDK's [`query.py`](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/_internal/query.py), [`subprocess_cli.py`](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/_internal/transport/subprocess_cli.py) and [`types.py`](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/types.py).

**Spawn**

```
claude -p --input-format stream-json --output-format stream-json --verbose [--include-partial-messages]
  [--include-hook-events] [--replay-user-messages] --permission-prompt-tool stdio
  --session-id <uuid> | --resume <uuid> [--fork-session]
  --setting-sources <list> --mcp-config <json|file> --strict-mcp-config [--permission-mode default|acceptEdits|plan|dontAsk|auto]
```

- The Python SDK always passes the three stream flags. It sets `CLAUDE_CODE_ENTRYPOINT=sdk-py` and `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, strips `CLAUDECODE`, and uses `stdio` as the permission prompt tool when `can_use_tool` is set. [S]
- **Strip every `CLAUDE*` variable.** A process started inside Claude Code inherits `CLAUDECODE`, `CLAUDE_CODE_CHILD_SESSION`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_JOB_DIR`, `CLAUDE_CODE_MESSAGING_*` and others; the TUI then reported "Transcript saving is off — inherited CLAUDE_CODE_CHILD_SESSION marker". [L]
- `--permission-prompt-tool` is hidden from help, but `stdio` works. [B][P][L]
- Pass `--permission-mode` explicitly: the owner's settings default to `auto`. In `default`, read-only Bash and Read are auto-allowed (`tool_result_meta.permission_decision.source:"config"`); writes and Edit prompt. [L]
- `--permission-prompts none` denies anything that would prompt and removes AskUserQuestion. [H][D]
- Since 2.1.302, `-p` starts in Manual mode. Without a permission host, approvals are denied. [D]
- `--bare` skips hooks, plugins, CLAUDE.md, auto-memory and the keychain, and it **never reads OAuth** (API key only). The docs say bare will become the default for `-p`, so watch for that. [H][D]
- `--session-id <uuid>` pre-assigns the session id. Reusing an existing id **in the same cwd** fails ("Session ID … is already in use"); in another cwd it creates an unrelated file, because ids are namespaced per project dir. [H][L]
- RSS: one idle headless process (claude.ai MCP is proxied over HTTP, no child processes) was 252 MB after `initialize` and 265 MB idle after one turn. [L]

**initialize** (`control_request {subtype:"initialize", hooks, supportedDialogKinds, sdkMcpServers, agents, systemPrompt, appendSystemPrompt, jsonSchema, …}`) [B][L]
- Answered in 0.8–3 s, after the user SessionStart hooks run (their `system/hook_*` events arrive first). Returns `commands[{name,description,argumentHint,builtin?}]`, `agents[{name,description,model?}]`, output styles, `models[{value,resolvedModel,displayName,supportsEffort,supportedEffortLevels,…}]`, `account{email,organization,subscriptionType,apiProvider}`, `pid`, `claude_code_version`, `current_permission_mode`, `session_state:"idle"`, `fast_mode_*`, `remote_control_*` and a **short** `capabilities` list (`ui_surface_v1`, `mcp_call_result_not_for_model_v1`).
- `supportedDialogKinds`: absent means the CLI "fails closed" (no dialog). Unknown kinds are accepted silently. The only kind the schema names is `refusal_fallback_prompt`; other `kind` literals (`permission_prompt`, `device_mcp_consent`, …) are candidates only. No `request_user_dialog` was observed. [B][L]

**stdin.** One JSON per line: `user`, `control_request`, `control_response` or `keep_alive`. [B][S]

```json
{"type":"user","uuid":"<uuid>","session_id":"","parent_tool_use_id":null,
 "message":{"role":"user","content":"text or blocks"},"priority":"now|next|later","origin":{"kind":"human"},"shouldQuery":true}
```

- **Receipts:** every stdin user message produces `command_lifecycle{command_uuid, state}`, states `queued → started → completed | cancelled`, keyed by our `uuid` (`msg_lifecycle_v1`). [L]
- `next` (the default): injected after the current tool result; the turn ends in **one** `result` with `user_message_uuids:[orig, next]` and `queued_turn_count:1`. This is Pi's steer. [L]
- `later`: its own turn after that `result`; `system/init` fires again. No `idle` arrives between queued turns: the state stays `running` until the queue drains. This is Pi's follow-up. [L]
- `now` (human origin, ≥2.1.286): a running Bash is **moved to the background, not killed** (tool_result "Command was moved to the background (ID: …)… it was not interrupted"); the turn ends `result{subtype:"success", stop_reason:"tool_use", terminal_reason:"aborted_tools"}`, the original command is `cancelled`, and the `now` message runs as the next turn. **No `system/turn_preempted` was emitted.** Whether `now` hard-aborts tools that can't be backgrounded is untested. [L]
- **Autonomous turns:** when a background task finishes, `system/task_notification` starts a turn on its own; its `result.user_message_uuids` is null. [L]
- `shouldQuery:false` appends the message without starting a turn. [B]
- A missing `origin` "fails closed at strict isHuman() trust gates". [B]
- `cancel_async_message {message_uuid}` on a queued message → `{"cancelled":true}` plus `command_lifecycle cancelled`; it never runs (a no-op if already dequeued). [B][L]
- `--replay-user-messages` echoes each stdin user record with `isReplay:true` **when it is dequeued**, not when received. It also echoes our `control_response`s on stdout, so ignore responses whose `request_id` isn't one of the CLI's. [L]
- **Interrupt** `control_request {subtype:"interrupt", cancel_queued?}` [D][B][S][L]:
  - while a tool runs and a `later` is queued → `{"still_queued":["<uuid>"]}` (no `cancelled` key). The running Bash gets a synthetic `tool_result is_error:true` ("The user doesn't want to proceed with this tool use… STOP…"), then a user text record "[Request interrupted by user for tool use]", then `result{subtype:"error_during_execution", is_error:true, terminal_reason:"aborted_tools", result:null}`, and the queued message **runs next**;
  - with `cancel_queued:true` → `{"still_queued":[],"cancelled":["<uuid>"]}`; the queued message gets `command_lifecycle cancelled` before the response, then the aborted result, then `idle`;
  - afterwards the model treats the interrupted call as a user rejection and won't rerun it unprompted;
  - feature-detect through `system/init.capabilities` (`interrupt_receipt_v1`, `interrupt_cancel_queued_v1`, …).

**stdout**

| Type | Facts |
|---|---|
| `system/init` | Arrives only after the first user message, and again at **every** turn start, queued turns included [L]. Keys: `cwd, session_id, tools, mcp_servers[{name,status,source}], model, permissionMode, slash_commands, terminal_slash_commands, apiKeySource, claude_code_version, output_style, agents, skills, plugins[{name,path,source,version}], capabilities, memory_paths, original_cwd, additional_directories, messaging_socket_path, fast_mode_state, per_turn_effort_active, view_mode, user_message_uuids` [L]. Its `capabilities` list is longer than initialize's: `interrupt_receipt_v1, interrupt_cancel_queued_v1, interrupt_send_now_v1, interrupt_requeue_taken_v1, msg_lifecycle_v1, request_marker_lists_v1, lifecycle_wakeup_source_v1, sdk_mcp_tools_list_changed, sdk_mcp_manifests, mcp_read_resource_v1, mcp_tool_ui_meta_v1, ui_surface_v1, mcp_call_result_not_for_model_v1` — **feature-detect from here** [L]. MCP `status` may be `connected`, `pending` or `needs-auth`; connecting doesn't block init [L]. |
| `assistant` | An API message with `content` blocks, plus `parent_tool_use_id` and optional `agent_id`. |
| `user` | Tool results. `tool_use_result` holds structured output. [D] |
| `stream_event` | Needs `--include-partial-messages`. A raw SSE event plus `parent_tool_use_id`, `ttft_ms`, `api_message_id`. [D][B] |
| `result` | `subtype`: success, error_max_turns, error_during_execution, error_max_budget_usd or error_max_structured_output_retries. Fields include `is_error`, `num_turns`, durations, `total_cost_usd`, `usage` (with `cache_creation_input_tokens`, `cache_read_input_tokens`, `cache_creation.{ephemeral_5m,1h}`), per-model `modelUsage{…,contextWindow,maxOutputTokens}`, `model_usage_since_last_result`, `permission_denials`, `stop_reason`, `terminal_reason`, `ttft_ms`, `result_index`, `subagent_stats`, `deferred_tool_use`, `user_message_uuids` and `queued_turn_count`. A `/compact` result has `num_turns:0, stop_reason:null`. [D][S][L] |
| subagents | Messages carry `parent_tool_use_id` set to the Agent/Skill `tool_use` id. Only tool_use and tool_result blocks are forwarded unless `--forward-subagent-text` is set. The Agent tool **backgrounds subagents by default** (`isAsync:true`); completion arrives as `system/task_notification` (and a `<task-notification>` user record in the transcript). Related: `system/task_started`, `task_progress`, `task_updated`, `background_tasks_changed`; control `stop_task`. [D][H][B][L] |
| `system/compact_boundary` | `compact_metadata{trigger, pre_tokens, post_tokens?, duration_ms?}` [D][B] |
| `system/session_state_changed` | `idle\|running\|requires_action`. Only emitted with `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`. The docs call it the "authoritative turn-over signal". `idle` and `result` can arrive in either order. `requires_action` preceded every `can_use_tool` (6/6, AskUserQuestion included), and `running` followed the answer or cancel. [D][B][L] |
| `rate_limit_event` | After each API response: `rate_limit_info{status:"allowed", resetsAt, rateLimitType:"five_hour", overageStatus, isUsingOverage, unifiedWindows{five_hour{utilization,resetsAt,status}, seven_day{…}}}`. Warning and rejected states weren't observed. [L] |
| hooks | `system/hook_started\|hook_progress\|hook_response`, with `--include-hook-events` (the user SessionStart hooks also appear before the initialize response [L]). [D] |
| other | `system/api_retry`, `permission_denied`, `status`, `informational`, `notification`, `tool_progress`, `prompt_suggestion`. [D][S][B] |

**Control protocol.** The envelope is `{"type":"control_request","request_id","request":{"subtype",…}}`, answered by `{"type":"control_response","response":{"subtype":"success"|"error","request_id","response"|"error"}}`. The CLI withdraws its own pending request with `{"type":"control_cancel_request","request_id"}` [L]. An unknown subtype returns "Unsupported control request subtype". [S][P]

- **Host → CLI** [B]. Those marked * were exercised [P][L].
  - `initialize`* (above).
  - `interrupt`*, `set_permission_mode`, `set_model`, `set_max_thinking_tokens`, `apply_flag_settings`, `get_settings`, `update_settings`.
  - `get_context_usage`* `{detail?: summary|full}`: no API call; works idle before any turn (`apiUsage:null`) and mid-turn (40 ms). Keys: `categories[{id,name,tokens,kind}], totalTokens, maxTokens, rawMaxTokens, percentage, model, autoCompactThreshold, isAutoCompactEnabled, autocompactSource, messageBreakdown, apiUsage{input,output,cache_*}, memoryFiles, mcpTools, skills, slashCommands`. **`summary` still includes the large `gridRows`: about 20 KB per call.** [L]
  - `get_usage`*: 300–500 ms, makes a network call. `{session{total_cost_usd,…,model_usage}, subscription_type, rate_limits{five_hour{utilization,resets_at,…}, seven_day, ~25 codename keys (null)}, limits[{kind,group,percent,severity,resets_at,is_active}], spend, extra_usage, seven_day_breakdown, behaviors}`. The codename keys suggest it is **unstable**: read only `limits[]` and `rate_limits.five_hour|seven_day`, tolerantly. `get_session_cost` returns preformatted text only. [L]
  - MCP: `mcp_status`* → `{mcpServers}`, `mcp_set_servers`, `mcp_toggle {serverName,enabled}`, `mcp_reconnect`, `mcp_read_resource`, `mcp_authenticate`, `mcp_clear_auth`.
  - `cancel_async_message`*; also `rewind_files` (needs `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`), `stop_task`, `get_task_output`, `rename_session`, `reload_plugins`, `reload_skills`, `list_models`, `list_permission_rules`, `seed_read_state`, `register_repo_root`.
- **CLI → host** (the host must answer):
  - `can_use_tool`. Observed fields [L]: `tool_name, display_name, input, description, permission_suggestions[{type: addRules|addDirectories|setMode, rules?, directories?, mode?, behavior?, destination: localSettings|session}], blocked_path?, tool_use_id, requires_user_interaction?`; `title`, `decision_reason` and `agent_id` (schema [B]) didn't appear. Answer `{behavior:"allow", updatedInput?, updatedPermissions?}` (a rewritten `updatedInput` runs as rewritten [L]) or `{behavior:"deny", message, interrupt?}` (→ an `is_error` tool_result with the message, and `result.permission_denials[{tool_name,tool_use_id,tool_input}]` [L]). `updatedInput` was required before 2.1.207. It may stay pending indefinitely. [B][S][D]
  - **Withdrawal:** a `priority:"now"` message or an `interrupt` while `can_use_tool` is pending → `control_cancel_request` for it; the tool_result reads "Tool permission request aborted" (`permission_decision.source:"user_abort"`), and a late `allow` is silently ignored. [L]
  - **AskUserQuestion** arrives as `can_use_tool{tool_name:"AskUserQuestion", input:{questions:[{question, header(≤12ch), options:[{label,description,preview?}](2–4), multiSelect}](1–4)}, tool_use_id, requires_user_interaction:true}`. Answer `allow` with `updatedInput:{questions, answers:{"<question text>": "label" | ["l1","l2"]}, response?}`; the tool_result reads `Your questions have been answered: "…"="Pear"…` and `tool_use_result` holds `{questions, answers}`. Single-select verified [L]; multi-select not. Unavailable in subagents; needs a permission host. [D]
  - `hook_callback {callback_id, input, tool_use_id}`, for hooks registered in `initialize`. [S][B]
  - `elicitation {mcp_server_name, message, mode: form|url, requested_schema, url}` → `{action: accept|decline|cancel, content?}`. [B]
  - `request_user_dialog {dialog_kind, payload}` → `{behavior: completed|cancelled, result}`. Only sent for `initialize.supportedDialogKinds`. [B]
  - `mcp_message` and `oauth_token_refresh` are internal. [B][S]
  - Alternative: a `PreToolUse` hook that returns `permissionDecision:"defer"` ends the turn with `stop_reason:"tool_deferred"`, to be resumed later. This only works when the turn has a single tool call. [D]

**Sessions**
- Transcripts live at `~/.claude/projects/<cwd, each non-alphanumeric → '-'>/<id>.jsonl`; subagents at `<id>/subagents/agent-<agentId>.jsonl` plus `.meta.json` (`agentType, toolUseId, spawnDepth, finished`). Names over 200 characters are truncated and hashed. `CLAUDE_CONFIG_DIR` and `CLAUDE_CODE_PROJECT_DIR_NAME` relocate them, and `--no-session-persistence` disables writing them. [D][L]
- `-p` sessions are hidden from the picker and from `--continue`, but `claude --resume <id>` works. A `-p` resume doesn't restore the permission mode, except plan mode. [D]
- **Handoff** [L]: headless session → interactive `claude --resume <id>` (in zmx, same cwd) showed the full history and continued under the same id; after the TUI exited, a headless `--resume` continued on the TUI's branch.
- **Workspace trust** [L]: S4 observed that `-p` does not record trust, first interactive attach can show the dialog, accepting writes to `~/.claude.json`, and `--bg` in an untrusted cwd was refused ("Workspace not trusted"). Follow-up probes in recovered Claude session `53107344-1b55-47c2-8ac5-ad0f17ec3752` (2026-10-24 02:02–02:05 UTC, transcript records 1447–1494; no standalone fixture) found parent trust covers children, main-CLI `--trust-workspace` is rejected, and `CLAUDE_BG_WORKSPACE_TRUSTED` has no interactive effect. These checks do not rule out every other pre-trust mechanism.
- **Two writers** [L]: an open TUI plus a headless `--resume` on the same id (or two headless `--resume`s) get no lock and no error. Both append to one JSONL, each continuing its own `parentUuid` chain, so the tree **forks** inside the file and neither sees the other's turns. On the next resume the most recently written leaf wins; the other branch is orphaned.
- `--resume` of a *background* session attaches to the live process (≥2.1.285). [D] `-p --resume <running bg id>` is **refused** before answering initialize ("That session is running in the background … Add --fork-session to branch off a copy instead"). `--bg --resume <id held by a live -p>` is **not refused**: it silently forks to a **new session id** with a copy of the history. [L]
- The TS SDK's `getSessionMessages` and `listSessions` (0.3.309) are the reference for parsing transcripts.

**Transcript hydration recipe** [L] (fixtures `transcript-*.jsonl`)
- **Read:** `user` (string content = prompt; `tool_result` blocks with structured `toolUseResult`; flags `isMeta`, `isCompactSummary`, `isVisibleInTranscriptOnly`, `turnOrigin: human|task_notification`, `promptSource: sdk|system`, `origin`); `assistant` (**one content block per record**: merge by `message.id`; on haiku, `thinking` blocks are empty plus a signature); `system` (`compact_boundary` with `parentUuid:null`, `logicalParentUuid`, `compactMetadata{trigger,preTokens,preservedSegment{headUuid,anchorUuid,tailUuid}}`; `turn_duration`).
- **Skip but index:** `attachment` (about 60% of records, and **they sit in the `parentUuid` chain**, so index every record that has a uuid), `queue-operation`, `last-prompt{leafUuid}`, `api-request`, `api-request-blob` (the full system prompt and CLAUDE.md text: never render or ship it), `api-request-shape`, `atis-latch`, `cost-state`, `file-history-snapshot`, `mode`, `permission-mode`, `ai-title`, `agent-name`.
- **Walk:** index by uuid → choose the leaf (the last written user or assistant record; `last-prompt.leafUuid` is a candidate, unverified) → follow `parentUuid`, crossing a compact boundary via `logicalParentUuid` if pre-compact history is wanted → keep user and assistant records. Sidechain records (`isSidechain:true, agentId`) are in the subagent file, linked to the Agent `tool_use` through `toolUseResult.agentId`. `/compact` appears as user records `<command-name>/compact</command-name>` and `<local-command-stdout>`.

**MCP and config scoping**
- `--mcp-config` plus `--strict-mcp-config` means "only use MCP servers from --mcp-config". Since 2.1.246 it also skips approval waits for `.mcp.json` servers. [H][D]
- **Verified [L]:** strict mode leaves only the `--mcp-config` servers (source `dynamic`): it drops project `.mcp.json`, claude.ai connector and plugin-provided servers. Plugins themselves still load (LSP plugins, plugin skills), and so do the user's hooks (e.g. a `PreToolUse` no-git hook) and CLAUDE.md.
- claude.ai connectors (source `claudeai`) are a separate source. `--setting-sources` **never** removes them (`--setting-sources project` drops user plugins but keeps the connectors) [L]; outside strict mode they need `ENABLE_CLAUDEAI_MCP_SERVERS=false` or `disableClaudeAiConnectors:true` [D]. `--setting-sources project,local` also drops the user's permission and model settings.
- Other scoping flags: `--settings`, `--tools`, `--allowedTools`/`--disallowedTools`, `--plugin-dir`, `--agents`, `--add-dir`, `--safe-mode`, `--restricted`. [H]
- Without `--bare`, `-p` runs project hooks and `.mcp.json` servers with **no trust dialog** (a project server connected with no prompt [L]). [D]

**`--bg` and agent view**
- A per-user supervisor hosts background sessions. They auto-isolate into `.claude/worktrees/` and are reaped after about 1 h idle. [D][H] S4's bg runs showed no worktree isolation; why is unknown. [L]
- `--bg` and `-p` are mutually exclusive. [D]
- `claude agents --json [--all] [--cwd]` is the supported way to read session state from outside. A live `-p` child shows as `{pid, cwd, kind:"interactive", startedAt, sessionId, name, status}` (no `id`/`state`) and disappears on exit; two writers show as two entries with the same `sessionId`. Background sessions add `id, state` (`working|blocked|done`); one waiting on permission is `status:"idle", state:"blocked"`. [D][P][L]
- `~/.claude/jobs/*` and `~/.claude/sessions/<pid>.json` are not stable. [D]

**Auth and policy**
- `-p` uses the normal credential chain: subscription OAuth, or `CLAUDE_CODE_OAUTH_TOKEN` from `claude setup-token`. [D][H][L]
- Subscription OAuth is for "ordinary, individual usage". Third parties may not route other users' requests through Free, Pro or Max credentials. A personal supervisor running the owner's own login seems to fall within own use. [D][I]
- All sessions share the account's 5-hour and weekly windows. Signals: `rate_limit_event`, `api_retry` with `error:"rate_limit"`, and `get_usage`. No cap on concurrent processes was found. [S][B][I]

**WorktreeCreate / WorktreeRemove hooks** (for later jj routing) [D]
- WorktreeCreate fires for `--worktree`, `EnterWorktree`, subagent `isolation:"worktree"` and bg isolation, and it replaces git. There is no matcher. The input is `{session_id, transcript_path, cwd, hook_event_name, name}`.
- A command hook prints the absolute path as its last non-empty stdout line. An HTTP hook returns `hookSpecificOutput.worktreePath`. Paths through symlinks or containing `.`/`..` are refused. The timeout is 600 s.
- WorktreeRemove receives `worktree_path`. Only the exit code counts, and the hook must delete the directory itself. It doesn't fire for subagent or workflow worktrees. Its "changed files" check uses git, so a jj hook must check for unsaved work itself.
- An untested jj sketch [I]: `jj workspace add --name "$name" "$dir" >&2 && echo "$dir"`, and later `jj workspace forget` plus `rm -rf`.

**Still unverified after S4:** `elicitation`; `request_user_dialog`; multi-select AskUserQuestion; auto-compaction; `rate_limit_event` warning/rejected states; `--fork-session`; `stop_task`; hooks registered via `initialize`; leaf choice on resume; whether `now` hard-aborts tools that can't be backgrounded; `get_usage` field stability; macOS.

## ACP

Sources: [harnessnotes.com/acp](https://harnessnotes.com/acp) and the [schema](https://agentclientprotocol.com/protocol/schema).
- Protocol: JSON-RPC over stdio.
- Client calls: `initialize`, `session/new` (with a **required `mcpServers`**), `session/load` (replays history), `session/resume`, `session/list`, `session/close`, `session/delete`, `session/prompt`, `session/cancel`, `session/set_mode`, `session/set_config_option`.
- Agent calls: `session/update` (chunks, tool calls with kind/status/locations/diff, plan, commands, mode, compaction), `session/request_permission`, `elicitation/create` (form or URL), and `fs/*` and `terminal/*`.
- Gaps: no steer or queue mid-turn; no compaction instructions, stats or fork equivalents.

| Agent | Adapter | Load / resume | Per-session MCP | Permissions | Usage | Questions |
|---|---|---|---|---|---|---|
| Claude Code | `@agentclientprotocol/claude-agent-acp` 0.94 | yes / yes | stdio, http, sse | yes | tokens + cost | OAuth URL only |
| Pi | `pi-acp` 0.0.34 (wraps RPC; forks) | yes / no | ignored | dialogs only | context % | select/confirm |
| Codex | `codex-acp` | yes / yes | stdio, http | yes | yes | — |
| OpenCode | `opencode acp` | yes / yes (2.x) | stdio, http | yes | yes | `elicitation/create` |
| Cursor | `agent acp` | yes / no | yes | yes + `cursor/ask_question` | no | yes |

Cursor's ACP sessions are separate from its terminal chats, so attach varies by agent.

## jj workspace names and roots (2026-11-16)

**[L] Local disposable-repository tests, Linux, jj 0.47.1.** `jj --ignore-working-copy workspace list -T 'name ++ "\t" ++ root.absolute() ++ "\n"'` lists each registered workspace name with its absolute root, so a name reused at another path can be told apart before `workspace forget` (`crates/demi-daemon/tests/workspace.rs`). `workspace forget --ignore-working-copy` unregisters a workspace whose directory was deleted by hand without snapshotting the owner's checkout. macOS and other jj versions are not revalidated.

## jj repository identity (M2-10)

Local disposable-repository probe on Linux, jj 0.46.0 (2026-10-30; no harness/network): `jj root` / `jj workspace root` names the current workspace, not its owning checkout. The owner's checkout has a `.jj/repo` directory; `jj workspace add` creates a `.jj/repo` text pointer in the new workspace (observed `../../repo/.jj/repo`, relative to that workspace's `.jj`). M2-10 canonicalizes the directory or resolved pointer and takes its owning root for writer accounting, so symlinks, subdirectories, ordinary jj workspaces and Demi-created workspaces share one repo allowance. The fake-daemon writer-limit test covers a symlink to a separately added jj workspace. This is verified against this installed jj layout, not a stable-layout guarantee for future jj versions; macOS remains unverified.

## Crates and libraries

| Use | Choice (version checked 2026-10-22/23 unless marked S5b; S5b survey dated 2026-10-24) | Notes |
|---|---|---|
| TUI | ratatui 0.30.2 + crossterm | TUI owns the terminal backend. `demi-render` depends on neither crossterm nor tokio. |
| Async, process, IPC | tokio 1.54, nix 0.31, interprocess | The shim uses nix (process, signal, fs, user), tokio `current_thread` (rt, net, io-util, process, sync, time) and serde_json: 28 crates (S2b). |
| Registry | rusqlite 0.40 (bundled) | |
| Paths | etcetera 0.10, `base_strategy::Xdg` | `~/.config`, `~/.local/state` on both OSes. Not `dirs` (returns `~/Library` on macOS). |
| Notifications | notify-rust 4.18 | zbus on Linux; `mac-notification-sys` on macOS compiles Objective-C in `build.rs` (needs Xcode CLT; can't be cross-checked from Linux) and borrows a bundle id from a detached CLI. |
| Clipboard | arboard 3.7 (`wayland-data-control`, pure-Rust `wayland-backend`, no libwayland link) plus OSC 52 | The TUI owns it; a Wayland clipboard from a headless demid is unreliable. OSC 52 through zmx over SSH to kitty: owner-verified 2026-11-16 (manual `printf`). |
| MCP server | rmcp 3.7 (official) | |
| ACP | `agent-client-protocol-schema =1.12.0` (types only; default features off, `schemars`) | Demi's vocabulary, in `demi-protocol`. The `agent-client-protocol` 3.5.0 connection runtime is not used. |
| Schema export | schemars → JSON Schema (`schema/`); TS types for `demi-bridge` are generated from it when the bridge returns (M2) | |
| Markdown + wrapping | `tui-markdown =0.3.12` (default features off), `pulldown-cmark =0.13.5` (default features off), `ratatui =0.30.2`, `unicode-width =0.2.2`, `unicode-segmentation =1.13.3` | Exact pins from S5b. `tui-markdown` calls itself an experimental PoC; quality limits under S5b. |
| Highlighting | `syntect =5.3.0` + `two-face =0.5.2+bat-0.26.1`, pure-Rust `fancy` backend (owner) | Both backends work. Onig is faster on measured first grammar use but requires a C compiler; fancy has documented grammar exclusions. S5b had recommended Onig; the owner chose fancy. |
| Diff | `similar =3.2.0`, default features off (`std,text`) | No ratatui coupling; Demi owns the unified-diff gutter. |
| Mermaid | `merman =0.9.2`, default features off, ASCII flowchart + sequence and `png` (always built in, owner 2026-11-07; no feature flag) | Owner preference; `OverflowPolicy::Error` with a notice and source fallback on any failure (`Fallback` produced a ~200-line key/value dump). `png` pulls `merman-render` (SVG layout) and `merman-export` → `resvg`/`usvg 0.47.0`, `tiny-skia 0.12.0`, `fontdb 0.23.0` (system fonts, pure Rust; on Linux it parses fontconfig files), `rustybuzz`, `ttf-parser`: 25 new lockfile packages, no system libraries. Size under "Kitty graphics". |
| Images | `image =0.25.10` (default features off: png, jpeg, gif, webp, bmp), `base64 =0.22.1`; kitty protocol code is Demi's own | `image` was already in the graph (via arboard; Demi adds the jpeg/gif/webp/bmp decoders); `base64` also comes with `usvg`. `ratatui-image` was not used: Demi needs placeholder rows inside its pre-wrapped `Line`s rather than a widget drawn into a `Rect`, plus its own detection that reads replies before crossterm starts. |
| Editor | `helix-core` git dependency at tag `25.07.1` (MPL-2.0, file-level copyleft; crates.io `helix-*` 0.0.0 are placeholders; releases about twice a year, none in over a year). About 150 crates (192 with build deps), including `tree-house`, whose C runtime builds via `cc` (no grammars; no feature drops it), `url`/ICU, `nucleo`, `chrono`, `encoding_rs`, `imara-diff`, two regex engines, and `helix-loader` (build.rs runs `git rev-parse`). It pins `unicode-width =0.1.12`, so 0.1 and 0.2 both build. +40 s cold debug build (helix-core alone: 62 s debug, 129 s release), +2.9 MB stripped. | Free from helix-core: grapheme stepping and deletion, `w`/`b`/`e` word classes, `move_vertically`, `Selection`/`Transaction`/`History` (multi-cursor edits, grouped undo), `select_on_matches`, `textobject_word`. Owned: keymap and dispatch, `x`, `>`/`<`, `C`, `o`/`O`, `n`/`N`, `gw` labels, soft wrap, rendering, prompt (keymaps live in `helix-term`, which can't be embedded). No Helix-style ratatui widget exists (edtui, tui-textarea, hjkl-*, vimrealm are Vim/Emacs). |
| Build caches | Cargo `target-dir` | A `target-dir` shared across jj workspaces of one repo was tried and dropped (2026-10-25): Cargo reused another workspace's compiled crate when the local source was older (reproduced: workspace B's binary printed A's output), so parallel workspaces got wrong test results. Each workspace builds into its own `target/`. |
| PTY preview (only if needed) | tui-term 0.3.4 + vt100 0.18.1 / portable-pty 0.9 | |
| Claude types | own serde | `claude-agent-sdk-rs` 0.6 and `cc-sdk` 0.8: low adoption, reference only |

**Transcript-copy provenance (static pinned-source check, 2026-11-09).** `tui-markdown 0.3.12` exposes string input, not an event/source-map API (`src/lib.rs`, `src/renderer/mod.rs`). Its `text()` turns ordinary text events into owned spans; `soft_break()` emits an unstyled borrowed `" "`, distinct from code/image styles and the leading blockquote prefix space. `renderer/table.rs` surrounds each cell's content with separate generated padding spans and dedicated border spans; its optional width wraps cells and elides boundary whitespace before returning `Text`. Boundary skipping tests complete graphemes with `chars().all(char::is_whitespace)`, so a space plus combining mark is retained even when an adjacent plain space is dropped. The wrapped-cell path calls ratatui-core 0.1.2 `Span::styled_graphemes`, which filters graphemes containing control characters, including tabs; the unwrapped/natural-width path keeps the original spans. Demi reads those span boundaries without modifying Markdown, uses a natural-width render only for logical table cells, and aligns visible characters through elided source bytes rather than requiring a literal contiguous substring. It retries elidable leading grapheme prefixes before committing a complete fragment match, avoiding ambiguous scalar-space matches. These are version-specific internals, not a stable library source-map guarantee: re-check them and run the copy regressions when upgrading the pin. No vendored renderer or additional dependency.

**Rejected or out of scope:**
- termimad: not ratatui-native;
- md-tui: AGPL;
- edtui and ratatui-textarea: Vim model, no Helix;
- TS options: pi-tui with Pi components (Pi coupling, about 1 s and 130 MB import), OpenTUI (needs Bun or Node ≥26.4 FFI, pre-1.0), Ink (no markdown, diff or editor; poor at streaming).

## Release profile (2026-11-07, Linux)

The interrupted Claude session's five builds used Rust 1.96.1, `TMPDIR=/tmp` and `cargo build --release --locked -p demi` in the separate `demi-media` workspace (images/Mermaid work, before its mainline integration), with a distinct target directory per variant. Retained ELF artifacts match these byte counts; `file` identifies only the default as unstripped. Source evidence: session `53107344-1b55-47c2-8ac5-ad0f17ec3752`, job `sizes.sh` / `sizes.log`.

| Profile (all retain opt-level 3 and unwinding) | Binary bytes | After external strip | Build seconds |
|---|---:|---:|---:|
| Cargo defaults | 43,323,160 | 35,787,000 | 1106 |
| Strip symbols | 35,788,664 | 35,788,408 | 439 |
| Strip + thin LTO | 35,789,432 | 35,789,176 | 352 |
| Strip + fat LTO | 31,033,528 | 31,033,272 | 543 |
| Strip + fat LTO + one codegen unit | 29,417,368 | 29,417,112 | 525 |

Selected the last variant: 32.1% smaller than the unstripped default, 17.8% smaller than the externally stripped default. Thin LTO gave no size benefit in this sample. These are single sequential builds, not a controlled compile-time benchmark; the timings do not prove a speedup or stable build cost. The script piped Cargo output through `tail` without `pipefail`, so its exit status alone was not proof of build success. No runtime throughput, latency or memory comparison was made; no macOS measurement. Sizes are for that media-workspace build, not a measured release build of the combined mainline tree.

The [Cargo profile reference](https://doc.rust-lang.org/cargo/reference/profiles.html) documents strip modes, fat/thin LTO, and the defaults (`opt-level = 3`, `panic = "unwind"`, 16 non-incremental codegen units). Keep speed optimization and task-local panic unwinding rather than choosing size-oriented `"s"`/`"z"` or `panic = "abort"`; symbol stripping trades away symbolized release backtraces. The profile changes build settings only; the reviewed images/Mermaid display work was integrated separately.

## Thinking color (2026-11-05, static local inspection)

- The thinking style path is `demi-render::tool::thinking_lines` → `TranscriptView::layout` → the TUI's unstyled transcript `Paragraph` → ratatui's crossterm backend. No Demi theme/palette is applied in between. In pinned `ratatui-crossterm` **0.1.2** (`src/lib.rs`, `From<Color>`), `Color::Gray` becomes crossterm `Grey`; **crossterm 0.29.0** (`src/style/types/colored.rs`) emits foreground `38;5;7`. `Gray` names ANSI palette slot 7, not a guaranteed neutral RGB gray.
- Read-only inspection of the owner's `~/.config/kitty/kitty.conf` shows `theme.conf`, `${KITTY_OS}.conf`, then `current-theme.conf`. The selected theme is **Rosé Pine Dawn**: `foreground`, `color7` and `color15` are all **`#575279`**, a purple hue, on `#faf4ed`; `theme.conf` sets `dim_opacity 0.75`. Thus the configured terminal ANSI palette explains purple thinking even when the Rust style is `Color::Gray`; using `Reset` would also retain that purple foreground. `~/.config/demi/config.toml` contains only launch-env/director settings, no color override (Demi theme configuration remains planned). No user configuration was edited.
- Thinking now requests `Indexed(248)` (`38;5;248`), the standard neutral light-gray ramp entry **`#a8a8a8`**, retaining DIM/ITALIC; no inspected Kitty config overrides this entry. Tool accents and semantic failure/status colors keep their existing ANSI slots. A focused rendering regression checks final cells and production-backend escape output without accessing a terminal.
- This is a **configuration/source finding, not live visual acceptance**: `TERM=xterm-kitty` and `COLORTERM=truecolor` are inherited, but the active terminal palette was not queried, and runtime palette overrides, DIM blending, SSH clients and macOS appearance remain unverified. The owner should visually confirm the gray with the new build.

## Editor/terminal input check (2026-11-04, Linux)

Local source checks and disposable PTYs only; these are **not** live Pi/mobile/macOS observations.

- `crossterm` **0.29.0**, `event/sys/unix/parse.rs`: legacy `0x08` decodes as `Char('h') + CONTROL`, `0x7f` as Backspace; Kitty CSI-u 127 decodes as Backspace with Press/Repeat/Release kinds. Before the fix, a real Demi fake-socket PTY submitted `KEEPxyz` unchanged after three ASCII BS bytes, versus `KEEP` after three DEL bytes. CSI-u Press + two Repeat events + Release already deleted exactly three graphemes. Raw-mode ICANON/ECHO were disabled and restored on exit; Repeat filtering or raw flags were not the reproduced defect. No capture establishes what the owner's iOS SSH client sends when held; a client emitting no repeat input cannot be repaired by key normalization.
- The installed **Helix 25.07.1 (`a05c151b`)** was exercised in an isolated-HOME scratch-file PTY with LSP disabled. `gw` forward/backward/mid-buffer candidates, Normal whole-word selection and Select extension agreed with Demi's public-API probe. Static comparison with `~/code/pi-extensions/extensions/helix-mode/{editor.ts,label-overlay.ts,__tests__/helix-editor.blackbox.test.ts}` confirms Pi's different current-word/proximity/move-only behavior; it is not Demi's spec (owner). Demi's `gw` was reachable and painted labels before this fix. The reproduced missing-prefix dead end at exact alphabet-group boundaries is inherited from pinned `helix-term/src/commands.rs` (`outer > labels.len()`); Demi now rejects a prefix unless a candidate exists. See the external regressions in `crates/demi-editor/tests/gw.rs`, the TUI PTY tests, and [DIVERGENCES](../crates/demi-editor/DIVERGENCES.md).

## Portability (S2b; Linux build, Apple targets type-checked)

| Need | Portable API/crate | `cfg(target_os)` in Demi? | Residual risk |
|---|---|---|---|
| Detach | `nix::unistd::{fork, setsid}` | no | fork before the runtime exists (done) |
| Lifetime lock | `nix::fcntl::Flock` | no | flock on NFS homes is weak; state is local by default |
| Process group / signals | std `CommandExt::process_group`, `nix::sys::signal::{kill, killpg}` | no | grandchildren that `setsid` themselves escape the group |
| Peer credentials | `tokio::net::UnixStream::peer_cred()` | no | std's `peer_cred` is unstable; nix gates SO_PEERCRED/getpeereid by OS, which would force a cfg |
| CLOEXEC pipe | `std::io::pipe` (Rust 1.87+) | no | `nix::unistd::pipe2` isn't on Apple targets |
| Socket path | one 103-byte limit, `/tmp/demi-$UID/s/<id>.sock` | no | tmp cleaners: systemd-tmpfiles should skip live sockets (untested); macOS `periodic` unverified |
| Notifications, clipboard, paths | notify-rust, arboard, etcetera | no | see the crates table |
| kitty tabs | `kitty @ launch --type=tab` via `std::process::Command` | no | needs `allow_remote_control` plus `listen_on` (`KITTY_LISTEN_ON`) |
| zmx | external binary | no | macOS unverified; its own daemon has the same cgroup exposure as S2c |
| Surviving a stopped terminal unit | none portable | Linux-only `systemd-run` could escape the unit | Owner accepts the risk; no Linux-only wrapper. |

## Terminal tools

- **zmx 0.8.1** (S3 [L], Linux): a session persister on libghostty-vt that claims kitty-graphics compatibility. Default socket dir `$XDG_RUNTIME_DIR/zmx`, relocatable with `ZMX_DIR`.
  - Interactive Pi consumes Ctrl+C typed through zmx without exiting; Pi rewrites its process title to plain `pi`, so its `--session` argv is only visible on the parent (`demi shim` or `demi attach-exec`) (dogfood [L]).
  - `zmx attach [--labels k=v] <name> <cmd…>` (no `--`) creates a session; with stdin from `/dev/null` the client exits 0 at once and the command keeps running in a PTY. `zmx attach <name>` from a terminal redraws the screen. `zmx list` shows `name=… pid=… clients=N … cmd=… <labels>`.
  - **`ZMX_SESSION` hazard:** when inherited (the caller is itself inside zmx), `attach` tries to switch the current client and fails (`session "…" does not exist`). Unset it.
  - `ctrl+\` (0x1c) detaches: the client exits 0 and the session survives. `ZMX_NO_DETACH_KEY` disables the key; `zmx detach` detaches all clients.
  - `zmx send <name> "$(printf 'text\r')"` types into the session; `zmx history <name>` dumps the rendered screen (byte-exact Unicode box drawing, S5).
  - **Exit:** the session disappears within about 1 s of its command exiting. `zmx wait <name>` blocks until then but exits **1** ("1 session(s) disappeared before completing"), losing the exit code; `history` is then gone, only `$ZMX_DIR/logs/<name>.log` remains. `zmx run <name> -d cmd` types into a login shell instead: `wait` returns the real code and `list` shows `ended=… exit_code=…`, but the shell outlives the command and needs `zmx kill`.
  - macOS: release tarballs `macos-aarch64` and `macos-x86_64`, and `brew install neurosnap/tap/zmx`; not run on a Mac.
  - `zmx attach` returns at once even with captured stdio pipes, and `zmx list` exits 0 when there are no sessions (verified with 0.8.1 during the M1 design audit; Demi's session probe relies on both).
  - Closing the terminal while a client is attached left the session running, and `zmx attach` from a new terminal reached it (owner dogfood, 2026-10-30 [L]). Untested: kitty graphics across reattach (see "Kitty graphics" below).
- **kitty**: `kitty @ launch --type=tab|window --cwd <dir> …` requires `allow_remote_control`.

### Kitty graphics (2026-11-07)

Static reading plus tests; **nothing here was observed in a live terminal**. Sources: kitty 0.44.0's bundled docs (`graphics-protocol.html` and `rowcolumn-diacritics.txt`, read from the local kitty install's HTML docs), Pi 1.5.0's installed `dist`, and merman 0.9.2's source.

- **Detection** (kitty docs): send `ESC_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA ESC\` and then `ESC[c`. A terminal with the protocol answers `ESC_Gi=31;OK ESC\` before its DA1 reply; DA1 alone means no support. `a=q` doesn't store the image. `q=2` suppresses all replies to a command. Crossterm 0.29.0's Unix parser does not recognize APC: a late graphics reply becomes Alt+_ plus ordinary keys. Demi therefore bounds an outstanding id=31 APC filter to 5 s after the probe, and a retained partial DA1 prefix to 1 s. Matching continuation keys wait at most 100 ms before idle replay; mismatches and non-key events replay candidates (a DA1 mismatch abandons its prefix). Unit/fake-PTY regressions cover late APC, uninterrupted split DA1, abandoned replies, and preservation/replay of owner input. **Reproduced residual:** a real `i` typed before a delayed `22;52c` suffix abandons DA1, so that suffix can still reach the editor; preserving input takes priority. A real key sequence completing an already consumed prefix is indistinguishable from a reply; tails beyond the graces are also unfiltered. This is not a lossless raw-input parser.
- **Unicode placeholders** (kitty ≥ 0.28): `a=T,U=1,c=,r=` creates a virtual placement. Cells of U+10EEEE carry diacritic-encoded row and column, plus an optional third diacritic for the id's high byte; the id's low byte is a 256-colour foreground. kitty fits the image into `c`×`r` cells keeping its aspect ratio. Only `d=i/I/r/R/n/N` deletes delete virtual placements. Direct transmission is base64 in chunks of at most 4096 bytes (`m=1` on all but the last).
- **Screen interactions** (kitty docs): entering the alternate screen clears its images, and `ESC[2J` clears images too. Whether `ESC[2J` also drops the virtual placements that Unicode placeholders use isn't stated. Demi re-sends visible images after an attach, `$EDITOR` or a resize (ratatui clears on resize).
- **Terminal coverage is assumed, not checked:** Ghostty is believed to draw Unicode placeholders. WezTerm and Konsole implement parts of the protocol but are not asked (they are believed to lack placeholders). zmx 0.8.1 says it is kitty-graphics compatible; its binary contains a `TERM=xterm-256color` string (a guess: the TERM it sets for sessions, which would keep Demi-inside-zmx text-only). tmux answers DA1 itself.
- **Pi 1.5.0** (static, `pi-ai` `types.d.ts`, `dist/core/tools/read.js`, `dist/utils/image-resize-core.js`): `ImageContent {type:"image", data (base64), mimeType}`. User message `content` is a string or text/image blocks. `read` of jpg/png/gif/webp/bmp returns a text note plus an image block. Images are resized to at most 2000×2000 and 4.5 MB of base64 before entering history. The adapter fixture `pi-1.5.0-crafted-images.jsonl` is crafted from these shapes, not recorded.
- **merman 0.9.2 PNG** (source): `RenderRequest::png` with `PngRequest {svg, options: RasterOptions}`. Without a font context, `merman-export` loads the system font database once per process (`OnceLock`). A one-off probe (2026-11-07, release, Linux): a 4-node flowchart rendered to 623×187 px at scale 1 in 128 ms, including font loading. Stripped probe binaries: ASCII only 7.00 MB, plus `svg` 13.03 MB, plus `png` 16.15 MB, so SVG adds about 6 MB and rasterizing about 3 MB.
- **Demi `demi` binary size** (release, Linux x86_64, rustc 1.96.1, 2026-11-07): before this work 32.69 MB (26.56 MB stripped); an experimental images-only build without Mermaid PNG export was 33.98 MB (27.64 MB stripped, +1.1 MB); with Mermaid PNG export 43.32 MB (35.78 MB stripped, +9.2 MB in all, of which Mermaid PNG export is +8.1 MB). A cold release build of `demi` with it took 10.5 min on this 4-CPU host under parallel load (not compared against a cold baseline).
- **Unverified live:** that kitty or Ghostty show the images and diagrams, with placement, clipping on scroll, deletion on resize, and re-sending after `space a`/`ctrl+g`; the startup query over SSH or under zmx; Termius; macOS (including font discovery for Mermaid).

## Spike findings

Short outcomes of the M0 spikes; the facts are folded into the sections above and into DESIGN. The spike code and full results were removed from the tree: the last revision that contains them (`spikes/*/RESULT.md`) is jj change `rsxmxkny` (commit `6e03f31d`). Their recordings live on in `fixtures/pi/` (S3) and `fixtures/claude/` (S4).

**S1: TS rendering with Pi components** (pi-tui and pi-coding-agent 1.4.0, Node 26.11). Rejected as an architecture and kept as the visual reference.
- Pi's components rendered replayed Pi transcripts and a Claude transcript converted in about 90 lines, offscreen, with streaming, no `~/.pi` access and no writes.
- Lessons that carry over: Claude Edit results carry no diff (synthesize a snippet-relative one or use `structuredPatch`); make absolute paths cwd-relative; strip the Read gutter; tables and fences render raw until they close while streaming; tool items must always close; a live edit preview that reads the file misleads once the edit has been applied.
- Costs: importing the Pi root took 0.9–1.3 s and 128–131 MB RSS; pi-tui alone took 125 ms and 62 MB.

**S2: Node shim** (Linux 6.19). All checks passed: the child survived a daemon `kill -9` and the log kept growing; replay resumed at seq + 1 with no gaps; 2 MiB and U+2028/2029 records arrived byte-identical; setsid survived SIGHUP/SIGKILL to the launcher's group; a 148-byte absolute socket path failed with EINVAL. Idle Node shim: 51 MB RSS. `kill -9` on the shim gives the child EOF and an orderly exit but leaves no `exit.json`. Edge cases are folded into DESIGN §4.

**S2b/S2c: native shim, unit survival, portability** (Linux 6.19, rustc 1.99, systemd 258). The Rust shim (565 lines; 577 KB binary) passed S2's scenario plus the listed requirements, 43/43 checks over 6 runs, with zero `cfg` attributes; `cargo check`/clippy pass for `aarch64-` and `x86_64-apple-darwin`. Idle RSS 1.5 MB, 1.7 MB after a 2 MiB record (peak 5.5 MB); 3M records ingested in 4.7 s, replayed in 1.17 s. These checks are now the `demi-shim` Rust tests (M1 ticket 03). **S2c:** `setsid` doesn't change cgroup membership: a `systemctl --user stop` of the launching scope, or any exit of a launching *service*, kills shim and child (no exit file → `interrupted`); killing only the scope's launcher doesn't. GNOME/KDE put apps in `app-*-<name>-*.scope` (low risk); some uwsm, app2unit and `systemd-run` setups run them as services (agents die with the terminal). Check with `cat /proc/$(pgrep -x kitty | head -1)/cgroup`. macOS launchd reparenting is plausible but unverified.

**S3: Pi live RPC, extension UI, zmx attach** (Pi 1.2.0, zmx 0.8.1). Facts in "Pi RPC" and "Terminal tools". Handoff RPC → zmx-attached TUI → RPC kept transcript continuity (`get_messages` returned seed + attached turn, and a new headless prompt recalled both). Not exercised: `/resume`, `/fork`, `/tree`; kitty graphics; macOS.

**S4: Claude Code live** (2.1.310, about $0.08 at haiku list price on the subscription). Facts in "Claude Code headless". Side effects on the owner's machine: a trust entry for `/tmp/demi-s4-handoff` in `~/.claude.json`, and disposable transcripts under `~/.claude/projects/-tmp-demi-s4-*`; bg sessions were removed with `claude stop`/`claude rm`. The owner chose to leave the remaining trust entry and transcripts in place (owner).

**S5: Codex render extraction** (rustc 1.99). Historical extraction and visual baseline only: Codex's markdown/wrap/highlight/diff code could be vendored behind a thin Demi layer (about 12.9k lines). The owner rejected vendoring. Its normalized-item fixtures live on in `demi-render`'s tests.

### S5b: pinned render crates

A standalone research prototype (2026-10-24) that chose the crate stack in "Crates and libraries"; `demi-render` (M1 ticket 09) is its product successor. One syntect backend: the owner chose pure-Rust `fancy`. S5b found no usable published OpenAI Codex TUI/markdown/Mermaid/diff crate among the names surveyed (not an exhaustive search).

- `tui-markdown` calls itself an experimental PoC. At widths 100 and 40: boxed tables differ from S5's lighter rules; narrow tables can grow tall; links show URLs rather than OSC 8; quote continuations and nested fences have styling gaps. Merman flowchart renders at width 100 but falls back to source at width 40; sequence renders at both.
- Streaming re-renders the **full document** per update and reports only a conservative stable prefix before a top-level blank line; candidates containing `[` are held because later reference links can change earlier spans. Tested 1/9-byte streams kept frozen rows and matched one-shot text/styles; cross-fence footnote numbering remains limited. This is not a universal equality claim.
- **Measurements** (Linux x86_64, rustc 1.96.1, 4 logical CPUs; one empty-target release build per backend, warm registry cache; full demo binary, stripped; host packages from `cargo tree`, root excluded):

  | Engine + merman | Clean release | Stripped demo | Host packages (normal / incl. build) | First TypeScript grammar |
  |---|---:|---:|---:|---:|
  | onig | 104.951 s | 10,015,136 B | 163 / 171 | 23.49 ms |
  | fancy | 107.865 s | 11,471,168 B | 166 / 170 | 286.81 ms |

  First-use timing is one process with a shared syntax-set load followed by grammar compilation, not a cold-process sample or a first-paint figure. Other first grammars: Rust 7.70/31.75 ms, Python 4.31/42.88 ms, shell 3.11/44.17 ms (onig/fancy). Onig needs a C compiler; fancy is pure Rust but two-face excludes some grammars (including PowerShell, Sass, ARM Assembly and Babel JavaScript).
- Size: about 950 library lines; the M1 estimate was 1.2–1.8k owned non-test lines plus tests.
- Not validated: Mac, kitty or zmx rendering; the spike's final report-only review was still pending when it closed.

**S6: `demi-editor` on helix-core.** 58 cases passed (17 ported owner cases, 33 README behaviours, 8 Helix extras), with five conflicting Pi-spec cases ignored; some Pi-mode quirks were preserved (Normal-mode motions moved rather than selected). The owner chose Helix as the authority; M1 ticket 10 rewrote those cases to Helix behaviour and records the remaining differences in [`crates/demi-editor/DIVERGENCES.md`](../crates/demi-editor/DIVERGENCES.md).
