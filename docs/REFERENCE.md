# Reference: external facts Demi depends on

Recorded facts with evidence; how Demi uses them is in [DESIGN](DESIGN.md). When a harness version changes, re-check these facts and rerun the codec fixtures.

**Evidence markers.** **[L]** live observation: S3 (Pi 1.2.0) and S4 (Claude) spikes, the recorded Claude trust follow-up, the owner's Linux dogfood (2026-10-30, Pi 1.4.0, zmx 0.8.1; it shows Demi's M1 Pi path works end to end but checked no field shapes), or a probe named in place. In the Pi section an unannotated [L] is S3 on Pi 1.2.0. **[D]** official docs. Claude-only: **[H]** `--help`; **[B]** Zod schemas in the binary (`strings`); **[P]** a local control-only probe (`--bare`, no model call, v2.1.309); **[S]** the Python SDK source; **[I]** inferred. "Static" means read from installed docs or source, not run.

## ntfy publishing

**[D]** (2026-11-08, [publishing docs](https://docs.ntfy.sh/publish/); no publication by agents). curl POST takes a plain-text body; `Title` and `Tags` alias `X-Title`/`X-Tags`; comma-separated emoji shortcode tags (`question`, `warning`, `white_check_mark`) expand to emojis; `Priority: 3` is the default (1 min … 5 max). Topics are 1–64 ASCII letters, digits, `_` and `-`. A self-hosted server needs [`upstream-base-url: https://ntfy.sh`](https://docs.ntfy.sh/config/#ios-instant-notifications) with a `base-url` matching the iOS app's server URL, which forwards a message-id poll for APNs wake-up; without it iOS delivery can be much delayed. The owner has tested Demi's notifications (reported 2026-11-18); self-hosted iOS forwarding is not separately recorded.

## Pi RPC (Pi 1.4.0)

Baseline: the installed `@earendil-works/pi-coding-agent` 1.4.0 (paths relative to it), read statically: `docs/{rpc,rpc-commands,rpc-extension-ui,json,message-types,session-format,extensions,cli,slash-commands,settings,mcp}.md`, `dist/modes/rpc/{rpc-mode.js,rpc-types.d.ts}`, `dist/core/agent-session.{js,d.ts}`, `dist/core/extensions/types.d.ts`, `dist/main.js`, `CHANGELOG.md`. Live facts and `fixtures/pi/` recordings are from 1.2.0. **1.4.0 re-check** (2026-10-30, static, not a package diff: no 1.2.0 package was available): framing, the launch and attach flags Demi passes, the `--session` path rule (`dist/main.js` `resolveSessionPath`), every command Demi sends and record it decodes, session format v3, built-in tool arguments (`edit{path, edits[{oldText, newText}]}`, `write{path, content}`, `read{path, offset?, limit?}`, `bash{command}`), `session_start`/`session_shutdown` and the cache-warming default are consistent with 1.2.0. Changes are marked **1.4.0** below.

**Transport**
- `pi --mode rpc [--session <path|id>] [--session-dir <dir>] [--model …] [--name …]` is a long-lived child. stdin: commands. stdout: responses, events, extension UI requests. stderr: diagnostics.
- Strict JSONL: split **only on LF**, never U+2028/2029 (Node's `readline` gets this wrong). Read stdout continuously: Pi honours backpressure and stalls.
- Closing stdin is an orderly shutdown (rc 0 within 0.2 s, even with a dialog pending) [L].
- Commands take an optional `id`, echoed in the response. Events carry no id, except `bash_execution_update`.
- **1.4.0** (static): `rpc-mode.js` passes `prompt`'s message, images, streaming behaviour, `source:"rpc"` and receipt callback to `session.prompt`; it does not forward command `_meta`, and user `message_end` doesn't echo it.

**Session path** [L]
- `--session /x/new/agent.jsonl` uses **exactly that path**, even if neither file nor directory exists; `get_state.sessionFile` echoes it at once. An existing file's header supplies `cwd` (1.4.0 `session-manager.js` `open`).
- The file is written **lazily**: it appears (header, `model_change`, `thinking_level_change`, system and user messages; parent dir created) when the first prompt's user `message_end` arrives; entries then append as each completes.
- Before the first prompt `sessionId` is random per launch; reopening after a turn keeps the header id.
- `--session-dir D --session-id <id>` names the file `D/<ISO-ts>_<id>.jsonl` (unpredictable before `get_state`); `--session-id` can't combine with `--session`.

**Commands**

| Need | Command |
|---|---|
| Work | `prompt {message, images?, streamingBehavior?}` → `data.disposition` started/queued/handled. **Busy without `streamingBehavior`** → `success:false` ("Agent is already processing…"). `"followUp"` queues a follow-up; **any other non-empty value (even `"now"`) steers**; ignored when idle. [L] |
| Steer / queue | `steer {message}`, `follow_up {message}`. **Idle:** both return `queued` and **don't start a run**; the next `prompt` starts one whose first model call gets the prompt *and* queued steers together (one reply, to the last steer: `pi-rpc-queue-abort`), then each follow-up gets its own turn. **Busy:** steers go after the current tool batch, one per turn (`steeringMode: one-at-a-time`), then follow-ups one per turn. [L] |
| Interrupt | `abort`: bash ends at once ("Command aborted", `isError`); the assistant message ends `stopReason:"error"`, `errorMessage:"This operation was aborted"`; then `agent_end`, `agent_settled{aborted:true}`, then the `abort` response (~8 ms). **Queued follow-ups don't run**: they stay pending for the next prompt (Pi's docs say otherwise; 1.4.0 `AgentSession.abort()` matches S3). **1.4.0:** an aborted model request ends `stopReason:"aborted"` (`pi-agent-core/dist/agent.js`, `pi-ai/dist/api/*`); which one Demi's interrupt sees on 1.4.0 is unverified. `clear_queue` returns `{steering:[…], followUp:[…]}` and emits an empty `queue_update`. [L] |
| State | `get_state` → model, thinkingLevel, isStreaming, isCompacting, sessionFile, sessionId, sessionName, messageCount, pendingMessageCount (works mid-turn [L]) |
| Stats | `get_session_stats` → tokens {input, output, cacheRead, cacheWrite, total}, cost, `contextUsage {tokens, contextWindow, percent}`; ~1 ms mid-turn [L]. **1.4.0** (static): `contextUsage` is omitted with no model or window; right after compaction only `tokens` and `percent` are null. |
| History | `get_messages`, `get_entries`, `get_tree`, `get_last_assistant_text` |
| Context | `compact {customInstructions?}`: a manual compaction first aborts an active run (which settles first), doesn't continue it, and leaves queued follow-ups pending (1.4.0 static, `agent-session.js` `compact()`). Also `set_auto_compaction`, `set_auto_retry`. |
| Model | `set_model`, `get_available_models`, `set_thinking_level` |
| Commands | `get_commands` → extension commands, prompt templates, skills (15 with the owner's defaults, 7 with `--no-extensions` [L]); run with `prompt "/name"`. Built-in TUI commands are unavailable. |
| Session | `new_session {parentSession?}`, `switch_session`, `fork`, `clone`, `set_session_name`, `export_html` |

**Entry hydration** (static 1.4.0 re-check of the 1.2.0 record; used live in the dogfood attach [L])
- `get_entries{since?}` → `{entries, leafId|null}`. Entries exclude the header and keep append order, including abandoned branches and pre-compaction messages; `leafId` is independent of that order.
- `since` is exclusive; an unknown id fails `Entry not found: <id>`. No `limit` or reverse query.
- `getBranch()` walks raw `parentId`s to the root; a raw compaction entry (`summary`, `firstKeptEntryId`, `tokensBefore`) deletes no history. Entry timestamps are ISO strings; nested message timestamps Unix ms.
- Every append moves the leaf; loading a session sets it to the last entry. Navigation alone (`/tree`) isn't saved.

**Events**
- `message_update` (`assistantMessageEvent`: `text_delta`, `thinking_delta`, `toolcall_delta`, …); tool execution start/update/end; `queue_update{steering[], followUp[]}` with the full queue on every change [L]; `compaction_start`/`compaction_end`; retry events; `entry_appended`.
- `agent_end{messages, willRetry}` carries the run's messages, system message included (12 KB for 6 messages) [L].
- `agent_settled{aborted}`: Pi won't continue on its own. In S3 it always arrived in the same millisecond as `agent_end` [L]; statically, retries and compaction recovery start further runs (more `agent_end`s) before the one `agent_settled` (`agent-session.js` `_startRun`).
- **Retry** (1.4.0 static; `agent-session.js` `_handlePostAgentRun`/`_prepareRetry`, `pi-ai/dist/utils/retry.js`): each retry emits `auto_retry_start{attempt, maxAttempts, delayMs, errorMessage}`; success emits `auto_retry_end{success:true, attempt}`. A final failure **after at least one retry** runs assistant `message_end{stopReason:"error", errorMessage}` → `agent_end{willRetry:false}` → `auto_retry_end{success:false, attempt, finalError}` → `agent_settled{aborted:false}`. Classification is string patterns, non-retryable first. Retryable: `rate.?limit`, `too many requests`, standalone `429`, `500`, `502`, `503`, `504`, `520`, `524`, `overloaded`, `ResourceExhausted`, network and timeout wording; a usage-limit message matching one can be retried. **Not retried** (no `auto_retry_*`; just the error and `agent_settled{aborted:false}`): context overflow (compaction handles it), retry disabled, no retryable match, and explicit non-retryable strings (`insufficient_quota`, `quota exceeded`, `out of budget`, `billing`, `Monthly usage limit reached`, `available balance`, OpenCode `GoUsageLimitError`/`FreeUsageLimitError`, ChatGPT `subscription_sharing_usage_limit_exceeded` and, new in 1.4.0, `subscription_sharing_workplace_individual_usage_limit_exceeded`). OpenAI Codex rewrites every 429 to text like `You have hit your ChatGPT usage limit (<plan> plan). Try again in ~N min.`, which matches neither regex; `retry.provider.maxRetries` defaults to 0. An abort during backoff emits `auto_retry_end{success:false, finalError:"Retry cancelled"}`; aborting a streaming retry can emit `stopReason:"aborted"` and `auto_retry_end{success:true}`, so `agent_settled{aborted:true}` is the authority.
- **Nested tool calls** (static; since 0.99): tools calling `ctx.executeTool()` (built-in `codemode`, off by default) emit `tool_execution_*` with `parentToolCallId` and `toolCallId` `<parent>/<n>`, no assistant `toolCall` and no transcript entry. `tool_execution_end` carries `durationMs`.
- A session's first run emits a `role:"system"` `message_end` (system prompt sections) [L]; statically, later prompt or tool changes persist as `role:"system"` messages patching `sections`/`toolsAdded`/`toolsRemoved`.
- **Extension-side only:** `session_start{reason: startup|reload|new|resume|fork, previousSessionFile?}` and `session_shutdown{reason, targetSessionFile?}` on every session switch. `session_start` has **no** `sessionFile`: read `ctx.sessionManager.getSessionFile()`; `/clone` reports `fork` [L]. `resume` and `/fork` weren't exercised live.

**Extension UI sub-protocol**
- `extension_ui_request {id, method, …}`; `select`, `confirm`, `input` and `editor` expect `extension_ui_response {id, …}`. No request carried a `timeout` [L].
- **Cancel** only with `{"type":"extension_ui_response","id":…,"cancelled":true}` [L]. `abort` does **not** cancel a dialog whose tool passes no `signal` (rpiv-ask-user-question doesn't): the tool stays blocked, `isStreaming` stays true and the `abort` response never arrives (20 s observed). After `cancelled:true` the tool returns "User declined to answer questions", then `agent_settled{aborted:true}`, then the abort response. A dialog with a `signal` should resolve to its default on abort, silently (code reading).
- No "request closed" event; Pi drops ended dialogs silently; responses to unknown or resolved ids are ignored [L].
- Closing stdin with a dialog pending: rc 0 in 0.02–0.18 s; the session ends with an assistant `toolUse` with **no tool result**, and Pi reopens it fine [L].
- `notify`, `setStatus`, `setWidget`, `setTitle`, `set_editor_text` are fire-and-forget; `setStatus` without `statusText` clears [L]. `custom()` returns `undefined`; footer, header and editor replacement are no-ops. Under RPC `ctx.mode === "rpc"`, `ctx.hasUI === true`.

**Sessions**
- A JSONL tree (`id`/`parentId`) with a header holding `cwd` and optional `parentSession`; entries append on completion, so tailing gives message granularity only. No session lock is documented.
- Default location `~/.pi/agent/sessions/<encoded cwd>/`. With `--session-dir D`, `/clone` writes `D/<ts>_<uuid>.jsonl` at once (header `parentSession` = old file) and `/new` switches to a new file in D that appears after its first message [L].

**Cache warming** (`cache-warmer.js`; S3 code reading plus a 330 s idle measurement)
- `cacheWarming: "off"|"streaming"|"idle"`, **default `"streaming"`**, global only; streaming mode stops at `agent_settled`, so **idle warming never happens by default**. The owner's settings don't set it.
- Only models with `promptCache.{short,long}` qualify (bundled: only `anthropic.json`). `idle` mode is capped at 30 minutes and needs ≥ $0.05 expected savings. An extension can veto per process via `cache_warming_decision`; no CLI flag.
- Measured [L]: one turn, then 330 s idle → 0 stdout records, 0 `usage` entries, stats unchanged.

**Memory and startup** [L] (Pi 1.2.0; process tree after 15 s idle)

| Launch | Ready (`get_state`) | Idle RSS |
|---|---|---|
| owner's default extensions | 2.40 s | 164.5 MiB |
| `--no-extensions` | 1.64 s | 105.8 MiB |
| `--no-extensions -e rpiv-ask-user-question` | 1.98 s | 113.6 MiB |

**Not available** (still true in 1.4.0): attaching a TUI to a running RPC process; any transport but stdio; a flag to disable one extension (`--no-extensions`, which also drops `builtin:mcp`, `builtin:llama.cpp`, `builtin:codemode` and `builtin:tool-search`, plus an explicit `--extension` list; the `extensions` setting can exclude one, e.g. `"-builtin:mcp"`).

**Built-in MCP** (record only; `docs/{mcp,cli}.md`): 1.4.0 ships `builtin:mcp`: servers in `~/.pi/agent/mcp.json` and, for trusted projects, `.pi/mcp.json`; `pi mcp add|remove|list|login|logout`; per process `--no-mcp`, `--tools …,'mcp__<server>__*'` (whether unselected servers still connect wasn't checked), `--exclude-tools 'mcp__*'`, `pi.registerMcpServer()`. An extension registering `/mcp` replaces it (Pi then reads no `mcp.json`); the owner's `mcp` extension does.

### Pi extension API (1.4.0, static)

From `docs/{extensions,cli,rpc-commands,slash-commands}.md`, `dist/core/extensions/{types.d.ts,loader.js,virtual-modules.js}`, `dist/core/agent-session.js`, `dist/main.js`.

**Loading**
- `-e`/`--extension <path>` (repeatable) loads a `.ts`/`.js` file or directory through jiti: no build step. Runtime is Node ≥ 22.19 (`node:net` unix sockets available). Host-provided imports: `typebox`, `@earendil-works/pi-ai`, `pi-coding-agent`, `pi-tui`, `pi-agent-core`.
- The factory may be async; open no sockets or timers in it (some invocations load extensions without a session): start them in `session_start`, close them in an idempotent `session_shutdown`.
- **Noninteractive startup errors exit 1** (RPC included): a missing or throwing `--extension`; a tool or flag registered twice; an unregistered long `--flag` or unknown short option; mixed plain and `+name`/`-name` entries in `--tools`; an unresolved or ambiguous `--model`; an RPC session whose header cwd no longer exists; no model. A duplicate extension **command** isn't an error: `get_commands` lists `name:1`, `name:2`.

**API** (`ExtensionAPI`)
- `registerTool({name, label, description, parameters /*TypeBox*/, execute(toolCallId, params, signal, onUpdate, ctx), promptSnippet?, promptGuidelines?, defaultActive?, renderCall?, renderResult?, …})` → `{content, details, isError?}`; throwing gives a failed result; renderers run only in the TUI and HTML export.
- `sendMessage({customType, content, display, details?}, {triggerTurn?, deliverAs?: "steer"|"followUp"|"nextTurn"})`, stored as a `custom_message`: busy → queued as steer (default) or follow-up (`triggerTurn:false` appends after the turn); idle with `triggerTurn` → starts a run (`before_agent_start` sees `messageType:"custom"`), without → appended, no turn; `nextTurn` → held. It returns `void` and calls async `sendCustomMessage(...).catch(emitError)`, so returning isn't acceptance. The matching custom `message_end` is observable once processed, but extension hooks run **before** the session append: processing, not durable persistence (installed source and offline Pi 1.5.2 scripted-provider probe). `display:true` entries appear in hydration.
- `sendUserMessage(content, {deliverAs?, expandPromptTemplates?})` always triggers a turn; `deliverAs` is required while busy.
- `registerFlag(name, {type, default?, description?})`/`getFlag(name)` (long options only); `registerCommand(name, {description?, getArgumentCompletions?, handler})` lists in `get_commands` with `source:"extension"`.
- Events (`pi.on`): `session_start`; `session_shutdown` (also on stdin EOF, SIGTERM, SIGHUP); `agent_end`; `agent_settled`; `before_agent_start`; `turn_end`; `tool_call`; `input`; more. `before_agent_start` exposes mutable `systemPromptOptions.sections`; returning `systemPrompt` or `forceSystemPrompt` replaces the whole prompt.
- `ctx`: `mode`, `hasUI`, `cwd`, `sessionManager.getSessionFile()`, `isIdle()`, `getContextUsage()`, `compact()`, `shutdown()`.

**CLI flags**
- `--append-system-prompt <text|path>` (repeatable) and `--system-prompt`. In 1.4.0 `--append-system-prompt` overrides discovery of `APPEND_SYSTEM.md` rather than combining with it.
- `--model <pattern>`: `provider/id` or fuzzy, optional `:<thinking>`. Since 1.3.0 several matching providers resolve to the one with credentials, else ambiguity is reported.
- `--thinking off|minimal|low|medium|high|xhigh|max`, clamped to the model.
- `--tools <list>`: a plain-name list is an allowlist of built-in, extension and custom tools (`*` patterns) and filters out unnamed extension tools; a modifier-only `+name`/`-name` list modifies the default selection; mixing is a startup error. Since 1.3.0 a resumed session restores recorded active tools unless a selection overrides them; 1.4.0 also activates extension tools a branch never added or removed unless registered `defaultActive:false` (changelog #11062). Also `--exclude-tools`, `--no-tools`, `--no-builtin-tools`, `--no-extensions`.
- **Modifiers don't reach extension tools** [L] (2026-11-05, Pi 1.4.0, temporary HOME, no prompt or provider; a probe extension read `getActiveTools()` with the owner's `subagent` loaded): defaults `read,bash,edit,write,subagent`; `--tools -read` removed `read`, `+grep` added `grep`, `-subagent` left `subagent`; allowlist `read,bash` and `--exclude-tools subagent` removed it; unknown names in `--exclude-tools` or a `-name` modifier started normally.

**RPC for slash commands and controls** (`docs/rpc-commands.md`, `rpc-types.d.ts`)

| Command | Response `data` |
|---|---|
| `get_commands` | `{commands:[{name, description?, source: extension\|prompt\|skill, sourceInfo:{path, source, scope, origin, baseDir?}}]}`; skills are `skill:<name>`; duplicates `name:1`, `name:2`. Built-in-extension commands are listed (`/llama`, `/mcp`; `sourceInfo.path` `builtin:<name>`); under RPC `/llama` only notifies. Interactive built-ins aren't listed. |
| `get_available_models` | `{models}`, Model = `{id, name, api, provider, baseUrl, reasoning, input, contextWindow, maxTokens, cost}` |
| `set_model{provider, modelId}` | the Model; unknown → `Model not found: <provider>/<id>` |
| `cycle_model` / `cycle_thinking_level` | `{model, thinkingLevel, isScoped}` / `{level}`, or `null` |
| `set_thinking_level{level}`, `set_session_name{name}` | none (level clamped; empty name fails) |
| `get_available_thinking_levels` | `{levels}` |
| `compact{customInstructions?}` | after it finishes: `{summary, firstKeptEntryId, tokensBefore, estimatedTokensAfter, usage?, details}`, with `compaction_start{reason:"manual"}`/`compaction_end`. During a manual compaction `prompt` fails ("Cannot submit a prompt while compaction is in progress…"); automatic compaction doesn't block it. |
| `get_session_stats` | as above, plus `sessionFile, sessionId, userMessages, assistantMessages, toolCalls, toolResults, totalMessages` |
| `export_html{outputPath?}` | `{path}` (HTML only; the TUI's `/export` can write JSONL) |
| `get_last_assistant_text` | `{text}` or `{text:null}` |
| `bash{command, excludeFromContext?}` | `{output, exitCode, cancelled, truncated, fullOutputPath?}`; streams `bash_execution_update`; output reaches the model with the next prompt |

- **`prompt` disposition:** `started`, `queued` (busy), `handled` (an extension command or `input` handler consumed it; no run for this prompt, but the command may start its own run via `sendMessage`/`sendUserMessage`, with ordinary `agent_start`/`agent_settled`). A command's response comes after its handler returns; a throwing handler emits `extension_error{extensionPath:"command:<name>", event:"command"}` and still answers `handled`. Extension commands run while streaming.
- **`started` precedes `agent_start`** (static, installed Pi 1.5.2 `dist/core/agent-session.js` `prompt`/`_startRun`, 2026-11-18): the receipt is sent once model/auth preflight and `before_agent_start` handlers succeed, with `isStreaming` already true; `agent.prompt` then emits `agent_start`. An abort requested before `agent_start` aborts the run at it, and the `try/finally` around `agent.prompt` emits `agent_settled`. Between the receipt and that `try`, `_recordSelection()` appends to the session; if it throws (e.g. disk full), RPC swallows the error (the receipt was sent), no `agent_start`/`agent_settled` follows, and `isStreaming` stays true. A preflight failure answers `success:false` instead.
- `prompt` dispatches only extension commands, `/skill:` and templates; a built-in name such as `/compact` reaches the model as text.
- Interactive-only built-ins (`docs/slash-commands.md`): `/settings`, `/scoped-models`, `/login`, `/logout`, `/new`, `/resume`, `/tree`, `/fork`, `/clone`, `/import`, `/share`, `/bug`, `/trust`, `/reload`, `/hotkeys`, `/changelog`, `/quit`, and `/llama`. RPC equivalents exist for `/model`, `/thinking`, `/name`, `/session`, `/compact`, `/export` (HTML) and `/copy`.

**Extension load probe** [L] (2026-10-30, Pi 1.4.0, Node 26.12.1). `pi --mode rpc --session <tmp>/probe.jsonl --session-dir <tmp> --extension <XDG_DATA_HOME>/demi/bridge/<sha256>/index.ts` with only `get_state` and `get_commands` on stdin, then EOF; `HOME`, XDG dirs and `PI_CODING_AGENT_DIR` in a temporary home; `DEMI_SOCKET` a test socket. No credentials, prompt, provider or real daemon. Pi exited 0, both commands completed, and the socket captured the bridge `hello` (client `bridge`, then protocol 4, the probe agent id); without the Demi variables it made no connection. Verifies loading and the hello transport only.

**Offline bridge probes** [L] (Pi 1.5.2/1.6.0, Node 26.13.1). A disposable 1.5.2 RPC session loaded the v6 bridge from its content-addressed path, registered and activated `wait`, reconnected after a forced socket drop, and closed the bridge on both reload and quit. A separate 1.5.2 SDK probe observed the custom `message_end` extension hook before the message appeared in the session branch; an idle append without `triggerTurn` produced a public SDK event but not the extension hook. The retained 1.6.0 SDK journeys in `bridge/test/pi.journeys.ts` load the v7 bridge in a disposable Pi environment with an in-process scripted provider and Unix peer: real tool registration and validation, wait reply, reload, mixed claims across an abort, and reoffer after shared connection loss. They do not establish real-daemon or terminal behavior on their own; the daemon attach integration tests exercise the other side with the fake worker harness.

## Owner's Pi extensions (`~/code/pi-extensions`, ~20k lines of TS, against Pi 1.2.0)

| Extension | Headless under Demi | Relevance |
|---|---|---|
| **subagent** (`/vibe`) | Works, but nests a second orchestrator | The prototype: tools `subagent`, `subagent_send`, `subagent_wait`, `subagent_list`, `subagent_kill`; results pushed, capped at 16 KiB; no replay on restart; agent files `~/.pi/agent/agents/*.md`. `rpc.ts` hardening (LF-only, 8 MiB cap, skip huge `agent_end`, stderr tail, TERM→KILL); `fake-rpc.ts` modelled the fake harness; `environment.ts` holds the env-provider registry. |
| **mcp** | Works; the `/mcp` panel is `custom()`, so TUI-only. Emits an empty `setStatus{statusKey:"mcp"}` at startup and after tool calls [L]. The `--mcp` selection and child handoff are covered by mocked tests only. | One `mcp` proxy tool; servers off by default. `--mcp <names>` selects an exact comma-separated set (empty = none) and overrides saved state and inherited snapshots on `session_start`. Children get `PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT = {version:1, servers:[{name, identity}]}` (no credentials), validated against the child's own config. `identity = sha256(JSON.stringify([command,args,env,cwd,url,headers,auth]))[:16]` (key-order dependent). Catalog: `~/.pi/agent/mcp.json` plus `<cwd>/.mcp.json` (project wins). |
| **helix-mode** | Irrelevant | ~1.9k lines on Pi's `CustomEditor`; a historical UX reference only: real Helix is the private `demi-tui::editor` input spec (owner). |
| **rpiv-ask-user-question** (third party) | Works through `rpc-fallback.ts` as sequential dialogs [L]: select options `"1. red — Choose red."` plus `"3. Type something."` (opens an input titled `…\n\nType your answer:`); multi-select becomes an input with numbered options and placeholder `"1,3"`. `details.answers[]` holds `kind` option/custom/multi. Loses previews, real multi-select and tabbed review. One stderr warning about `typebox` peerDependencies. Its dialog passes no abort `signal`. | A sequence of inbox requests. |
| **builtin-rows**, `shared/tool-row.ts` | Renderers don't run headless | The compact row style `name <state> <params…> → <summary>`. |
| **todo** | Its widget arrives as `setWidget` | A widget in the agent view. |
| **notify** | Skips itself outside the TUI | Superseded by Demi notifications. |
| **pane-control** | Reads inherited `KITTY_*`; in S3 "kitten @ ls did not respond" only in the TUI, nothing headless [L] | Left alone (owner). |
| **plannotator** | Probably opens a browser (unverified) | — |
| **copy-response** | The clipboard is on the daemon host | Copy from the Demi TUI. |
| **claude-marketplace** | Sync works; its panel doesn't | Skills reach both harnesses the same way. |
| **improved-footer**, **prompt-stash** | No-op / TUI-only (`prompt-stash` emits one empty `setStatus` [L]) | — |
| scoped-tools, web-access, model-query, review-model-selector, gateway, no-git-for-jj | Work | — |

## Claude Code headless (v2.1.310)

Sources: [headless](https://code.claude.com/docs/en/headless), [TS SDK](https://code.claude.com/docs/en/agent-sdk/typescript), [user input](https://code.claude.com/docs/en/agent-sdk/user-input), [streaming input](https://code.claude.com/docs/en/agent-sdk/streaming-vs-single-mode), [sessions](https://code.claude.com/docs/en/sessions), [hooks](https://code.claude.com/docs/en/hooks), [agent view](https://code.claude.com/docs/en/agent-view), [mcp](https://code.claude.com/docs/en/mcp), [legal](https://code.claude.com/docs/en/legal-and-compliance), [auth](https://code.claude.com/docs/en/authentication), and the Python SDK's [`query.py`](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/_internal/query.py), [`subprocess_cli.py`](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/_internal/transport/subprocess_cli.py), [`types.py`](https://github.com/anthropics/claude-agent-sdk-python/blob/main/src/claude_agent_sdk/types.py). [L] here is S4: `claude -p` with the stream flags below, `--model haiku --effort low`, subscription OAuth, the owner's normal `~/.claude`, disposable git repos under `/tmp/demi-s4-*`; the S4 recording files are not retained in the checkout.

**Spawn**
```
claude -p --input-format stream-json --output-format stream-json --verbose [--include-partial-messages]
  [--include-hook-events] [--replay-user-messages] --permission-prompt-tool stdio
  --session-id <uuid> | --resume <uuid> [--fork-session]
  --setting-sources <list> --mcp-config <json|file> --strict-mcp-config [--permission-mode default|acceptEdits|plan|dontAsk|auto]
```
- The Python SDK always passes the three stream flags, sets `CLAUDE_CODE_ENTRYPOINT=sdk-py` and `CLAUDE_CODE_SDK_READS_SESSION_STATE=1`, strips `CLAUDECODE`, and uses `stdio` as permission prompt tool when `can_use_tool` is set. [S]
- A process started inside Claude Code inherits `CLAUDECODE`, `CLAUDE_CODE_CHILD_SESSION`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_JOB_DIR`, `CLAUDE_CODE_MESSAGING_*` and more; the TUI then reported "Transcript saving is off — inherited CLAUDE_CODE_CHILD_SESSION marker". [L]
- `--permission-prompt-tool` is hidden from help, but `stdio` works. [B][P][L]
- The owner's settings default to `auto`. In `default`, read-only Bash and Read are auto-allowed (`tool_result_meta.permission_decision.source:"config"`); writes and Edit prompt. [L]
- `--permission-prompts none` denies anything that would prompt and removes AskUserQuestion. [H][D] Since 2.1.302 `-p` starts in Manual mode; without a permission host, approvals are denied. [D]
- `--bare` skips hooks, plugins, CLAUDE.md, auto-memory and the keychain and **never reads OAuth** (API key only); the docs say it will become the default for `-p`. [H][D]
- `--session-id <uuid>` pre-assigns the id. Reusing one **in the same cwd** fails ("Session ID … is already in use"); another cwd creates an unrelated file (ids are per project dir). [H][L]
- RSS: one idle headless process was 252 MB after `initialize`, 265 MB idle after one turn (claude.ai MCP proxied over HTTP, no children). [L]

**initialize** (`control_request {subtype:"initialize", hooks, supportedDialogKinds, sdkMcpServers, agents, systemPrompt, appendSystemPrompt, jsonSchema, …}`) [B][L]
- Answered in 0.8–3 s, after user SessionStart hooks run (their `system/hook_*` events come first). Returns `commands[{name,description,argumentHint,builtin?}]`, `agents`, output styles, `models[{value,resolvedModel,displayName,supportsEffort,supportedEffortLevels,…}]`, `account`, `pid`, `claude_code_version`, `current_permission_mode`, `session_state:"idle"`, `fast_mode_*`, `remote_control_*` and a **short** `capabilities` list (`ui_surface_v1`, `mcp_call_result_not_for_model_v1`).
- `supportedDialogKinds` absent means the CLI fails closed (no dialog); unknown kinds are accepted silently. The schema names only `refusal_fallback_prompt`; other `kind` literals are candidates. No `request_user_dialog` was observed.

**stdin.** One JSON per line: `user`, `control_request`, `control_response` or `keep_alive`. [B][S]
```json
{"type":"user","uuid":"<uuid>","session_id":"","parent_tool_use_id":null,
 "message":{"role":"user","content":"text or blocks"},"priority":"now|next|later","origin":{"kind":"human"},"shouldQuery":true}
```
- **Receipts:** every stdin user message produces `command_lifecycle{command_uuid, state}` (`queued → started → completed | cancelled`), keyed by our `uuid` (`msg_lifecycle_v1`). [L]
- `next` (default): injected after the current tool result; the turn ends in **one** `result` with `user_message_uuids:[orig, next]`, `queued_turn_count:1` (Pi's steer). [L]
- `later`: its own turn after that `result`; `system/init` fires again; no `idle` between queued turns (Pi's follow-up). [L]
- `now` (human origin, ≥2.1.286): a running Bash is **moved to the background, not killed**; the turn ends `result{subtype:"success", stop_reason:"tool_use", terminal_reason:"aborted_tools"}`, the original command is `cancelled`, and the `now` message runs next. No `system/turn_preempted`. [L]
- **Autonomous turns:** a finished background task's `system/task_notification` starts a turn on its own; its `result.user_message_uuids` is null. [L]
- `shouldQuery:false` appends without a turn. A missing `origin` "fails closed at strict isHuman() trust gates". [B]
- `cancel_async_message {message_uuid}` on a queued message → `{"cancelled":true}` plus `command_lifecycle cancelled` (no-op if dequeued). [B][L]
- `--replay-user-messages` echoes each user record with `isReplay:true` **when dequeued**, and also echoes our `control_response`s, so ignore responses whose `request_id` isn't the CLI's. [L]
- **Interrupt** `control_request {subtype:"interrupt", cancel_queued?}` [D][B][S][L]: with a tool running and a `later` queued → `{"still_queued":["<uuid>"]}`; the Bash gets a synthetic `is_error` tool_result ("The user doesn't want to proceed…"), a user record "[Request interrupted by user for tool use]", then `result{subtype:"error_during_execution", is_error:true, terminal_reason:"aborted_tools", result:null}`, and the queued message **runs next**. With `cancel_queued:true` → `{"still_queued":[],"cancelled":["<uuid>"]}`, the message is `cancelled` first, then the aborted result, then `idle`. The model then treats the interrupted call as a rejection and won't rerun it unprompted. Feature-detect via `system/init.capabilities`.

**stdout**

| Type | Facts |
|---|---|
| `system/init` | Only after the first user message, then at **every** turn start, queued turns included [L]. Keys: `cwd, session_id, tools, mcp_servers[{name,status,source}], model, permissionMode, slash_commands, terminal_slash_commands, apiKeySource, claude_code_version, output_style, agents, skills, plugins, capabilities, memory_paths, original_cwd, additional_directories, messaging_socket_path, fast_mode_state, per_turn_effort_active, view_mode, user_message_uuids`. `capabilities`: `interrupt_receipt_v1, interrupt_cancel_queued_v1, interrupt_send_now_v1, interrupt_requeue_taken_v1, msg_lifecycle_v1, request_marker_lists_v1, lifecycle_wakeup_source_v1, sdk_mcp_tools_list_changed, sdk_mcp_manifests, mcp_read_resource_v1, mcp_tool_ui_meta_v1, ui_surface_v1, mcp_call_result_not_for_model_v1`. MCP `status` `connected`/`pending`/`needs-auth`; connecting doesn't block init. [L] |
| `assistant` | API message `content` blocks, plus `parent_tool_use_id` and optional `agent_id`. |
| `user` | Tool results; `tool_use_result` holds structured output. [D] |
| `stream_event` | With `--include-partial-messages`: raw SSE event plus `parent_tool_use_id`, `ttft_ms`, `api_message_id`. [D][B] |
| `result` | `subtype` success, error_max_turns, error_during_execution, error_max_budget_usd, error_max_structured_output_retries; `is_error`, `num_turns`, durations, `total_cost_usd`, `usage` (cache creation/read, `cache_creation.{ephemeral_5m,1h}`), per-model `modelUsage{…,contextWindow,maxOutputTokens}`, `model_usage_since_last_result`, `permission_denials`, `stop_reason`, `terminal_reason`, `ttft_ms`, `result_index`, `subagent_stats`, `deferred_tool_use`, `user_message_uuids`, `queued_turn_count`. A `/compact` result has `num_turns:0, stop_reason:null`. [D][S][L] |
| subagents | Messages carry `parent_tool_use_id` = the Agent/Skill `tool_use` id; only tool_use/tool_result blocks unless `--forward-subagent-text`. The Agent tool **backgrounds subagents by default**; completion arrives as `system/task_notification` (plus a `<task-notification>` user record). Related: `system/task_started`, `task_progress`, `task_updated`, `background_tasks_changed`; control `stop_task`. [D][H][B][L] |
| `system/compact_boundary` | `compact_metadata{trigger, pre_tokens, post_tokens?, duration_ms?}` [D][B] |
| `system/session_state_changed` | `idle\|running\|requires_action`, only with `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`; the docs' "authoritative turn-over signal". `idle` and `result` arrive in either order; `requires_action` preceded every `can_use_tool` (6/6); `running` followed the answer or cancel. [D][B][L] |
| `rate_limit_event` | After each API response: `rate_limit_info{status:"allowed", resetsAt, rateLimitType:"five_hour", overageStatus, isUsingOverage, unifiedWindows{five_hour{utilization,resetsAt,status}, seven_day{…}}}`. Warning and rejected states not observed. [L] |
| hooks | `system/hook_started\|hook_progress\|hook_response` with `--include-hook-events` (SessionStart hooks also before the initialize response [L]). [D] |
| other | `system/api_retry`, `permission_denied`, `status`, `informational`, `notification`, `tool_progress`, `prompt_suggestion`. [D][S][B] |

**Control protocol.** `{"type":"control_request","request_id","request":{"subtype",…}}` → `{"type":"control_response","response":{"subtype":"success"|"error","request_id","response"|"error"}}`. The CLI withdraws its own pending request with `control_cancel_request` [L]. Unknown subtypes return "Unsupported control request subtype". [S][P]
- **Host → CLI** [B] (* exercised [P][L]): `initialize`*; `interrupt`*, `set_permission_mode`, `set_model`, `set_max_thinking_tokens`, `apply_flag_settings`, `get_settings`, `update_settings`; `get_context_usage`* `{detail?}` (no API call; works idle and mid-turn, 40 ms; `categories, totalTokens, maxTokens, rawMaxTokens, percentage, model, autoCompactThreshold, isAutoCompactEnabled, autocompactSource, messageBreakdown, apiUsage, memoryFiles, mcpTools, skills, slashCommands`; **`summary` still includes `gridRows`, ~20 KB per call** [L]); `get_usage`* (300–500 ms, network call; `session, subscription_type, rate_limits{five_hour, seven_day, ~25 null codename keys}, limits[{kind,group,percent,severity,resets_at,is_active}], spend, extra_usage, seven_day_breakdown, behaviors`; the codename keys suggest it is **unstable**: read only `limits[]` and `rate_limits.five_hour|seven_day` [L]; `get_session_cost` is preformatted text); MCP `mcp_status`* → `{mcpServers}`, `mcp_set_servers`, `mcp_toggle`, `mcp_reconnect`, `mcp_read_resource`, `mcp_authenticate`, `mcp_clear_auth`; `cancel_async_message`*; `rewind_files` (needs `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`), `stop_task`, `get_task_output`, `rename_session`, `reload_plugins`, `reload_skills`, `list_models`, `list_permission_rules`, `seed_read_state`, `register_repo_root`.
- **CLI → host** (must be answered):
  - `can_use_tool` [L]: `tool_name, display_name, input, description, permission_suggestions[{type: addRules|addDirectories|setMode, rules?, directories?, mode?, behavior?, destination: localSettings|session}], blocked_path?, tool_use_id, requires_user_interaction?` (`title`, `decision_reason`, `agent_id` are in the schema [B] but didn't appear). Answer `{behavior:"allow", updatedInput?, updatedPermissions?}` (a rewritten input runs as rewritten [L]) or `{behavior:"deny", message, interrupt?}` (→ `is_error` tool_result plus `result.permission_denials` [L]). May stay pending indefinitely. [B][S][D]
  - **Withdrawal:** a `now` message or `interrupt` while `can_use_tool` is pending → `control_cancel_request`; the tool_result reads "Tool permission request aborted" and a late `allow` is ignored. [L]
  - **AskUserQuestion**: `can_use_tool{tool_name:"AskUserQuestion", input:{questions:[{question, header(≤12ch), options:[{label,description,preview?}](2–4), multiSelect}](1–4)}, requires_user_interaction:true}`. Answer `allow` with `updatedInput:{questions, answers:{"<question>": "label" | ["l1","l2"]}, response?}`. Single-select verified [L]; multi-select not. Unavailable in subagents; needs a permission host. [D]
  - `hook_callback {callback_id, input, tool_use_id}` for hooks registered in `initialize`. [S][B]
  - `elicitation {mcp_server_name, message, mode: form|url, requested_schema, url}` → `{action: accept|decline|cancel, content?}`. [B]
  - `request_user_dialog {dialog_kind, payload}` → `{behavior: completed|cancelled, result}`, only for `supportedDialogKinds`. [B]
  - `mcp_message`, `oauth_token_refresh` are internal. [B][S]
  - Alternative: a `PreToolUse` hook returning `permissionDecision:"defer"` ends the turn with `stop_reason:"tool_deferred"`; single-tool turns only. [D]

**Sessions**
- Transcripts at `~/.claude/projects/<cwd, non-alphanumerics → '-'>/<id>.jsonl`; subagents at `<id>/subagents/agent-<agentId>.jsonl` plus `.meta.json`. Names over 200 characters are truncated and hashed. `CLAUDE_CONFIG_DIR` and `CLAUDE_CODE_PROJECT_DIR_NAME` relocate them; `--no-session-persistence` disables them. [D][L]
- `-p` sessions are hidden from the picker and `--continue`, but `claude --resume <id>` works; a `-p` resume doesn't restore the permission mode except plan. [D]
- **Handoff** [L]: headless session → interactive `claude --resume <id>` in zmx (same cwd) showed full history and continued under the same id; after the TUI exited, headless `--resume` continued on the TUI's branch.
- **Workspace trust** [L]: `-p` doesn't record trust; the first interactive attach can show the dialog, and accepting writes `~/.claude.json`; `--bg` in an untrusted cwd was refused ("Workspace not trusted"). Follow-up probes (recovered session `53107344-1b55-47c2-8ac5-ad0f17ec3752`, 2026-10-24 02:02–02:05 UTC, records 1447–1494; no fixture): parent trust covers children, main-CLI `--trust-workspace` is rejected, `CLAUDE_BG_WORKSPACE_TRUSTED` has no interactive effect. Other pre-trust mechanisms aren't ruled out.
- **Two writers** [L]: a TUI plus a headless `--resume` on one id (or two headless) get no lock or error; both append to one JSONL on separate `parentUuid` chains, so the tree **forks**; the next resume takes the most recently written leaf and orphans the other.
- `--resume` of a background session attaches to the live process (≥2.1.285) [D]. `-p --resume <running bg id>` is **refused** before initialize ("…Add --fork-session…"); `--bg --resume <id held by a live -p>` silently forks to a **new id** with copied history [L].
- The TS SDK's `getSessionMessages` and `listSessions` (0.3.309) are the parsing reference.

**Transcript hydration recipe** [L] (fixtures `transcript-*.jsonl`)
- **Read:** `user` (string content = prompt; `tool_result` blocks with `toolUseResult`; flags `isMeta`, `isCompactSummary`, `isVisibleInTranscriptOnly`, `turnOrigin: human|task_notification`, `promptSource`, `origin`); `assistant` (**one content block per record**: merge by `message.id`; haiku `thinking` blocks are empty plus a signature); `system` (`compact_boundary` with `parentUuid:null`, `logicalParentUuid`, `compactMetadata{trigger,preTokens,preservedSegment{headUuid,anchorUuid,tailUuid}}`; `turn_duration`).
- **Skip but index** (they sit in the `parentUuid` chain): `attachment` (~60% of records), `queue-operation`, `last-prompt{leafUuid}`, `api-request`, `api-request-blob` (full system prompt and CLAUDE.md: never render or ship), `api-request-shape`, `atis-latch`, `cost-state`, `file-history-snapshot`, `mode`, `permission-mode`, `ai-title`, `agent-name`.
- **Walk:** index by uuid → choose the leaf (last written user or assistant record; `last-prompt.leafUuid` is an unverified candidate) → follow `parentUuid`, crossing a compact boundary via `logicalParentUuid` for pre-compact history → keep user and assistant records. Sidechain records are in the subagent file, linked through `toolUseResult.agentId`. `/compact` appears as `<command-name>/compact</command-name>` and `<local-command-stdout>` user records.

**MCP and config scoping**
- `--mcp-config` plus `--strict-mcp-config` = "only use MCP servers from --mcp-config"; since 2.1.246 it also skips approval waits for `.mcp.json` servers. [H][D]
- **[L]:** strict mode leaves only `--mcp-config` servers (source `dynamic`), dropping project `.mcp.json`, claude.ai connector and plugin servers. Plugins (LSP plugins, plugin skills), user hooks and CLAUDE.md still load.
- claude.ai connectors (source `claudeai`) are separate: `--setting-sources` never removes them [L]; outside strict mode they need `ENABLE_CLAUDEAI_MCP_SERVERS=false` or `disableClaudeAiConnectors:true` [D]. `--setting-sources project,local` also drops the user's permission and model settings.
- Other scoping flags: `--settings`, `--tools`, `--allowedTools`/`--disallowedTools`, `--plugin-dir`, `--agents`, `--add-dir`, `--safe-mode`, `--restricted`. [H]
- Without `--bare`, `-p` runs project hooks and `.mcp.json` servers with **no trust dialog** [D] (a project server connected unprompted [L]).

**`--bg` and agent view**
- A per-user supervisor hosts background sessions; they auto-isolate into `.claude/worktrees/` and are reaped after ~1 h idle [D][H]; S4's bg runs showed no isolation, reason unknown [L]. `--bg` and `-p` are mutually exclusive. [D]
- `claude agents --json [--all] [--cwd]` is the supported external view. A live `-p` child shows as `{pid, cwd, kind:"interactive", startedAt, sessionId, name, status}` and disappears on exit; two writers show as two entries with the same `sessionId`. Background sessions add `id, state` (`working|blocked|done`); waiting on permission is `status:"idle", state:"blocked"`. [D][P][L]
- `~/.claude/jobs/*` and `~/.claude/sessions/<pid>.json` are not stable. [D]

**Auth and policy**
- `-p` uses the normal credential chain: subscription OAuth, or `CLAUDE_CODE_OAUTH_TOKEN` from `claude setup-token`. [D][H][L]
- Subscription OAuth is for "ordinary, individual usage"; third parties may not route other users' requests through Free, Pro or Max credentials. A personal supervisor on the owner's own login seems to be own use. [D][I]
- All sessions share the account's 5-hour and weekly windows; signals are `rate_limit_event`, `api_retry` with `error:"rate_limit"`, and `get_usage`. No cap on concurrent processes was found. [S][B][I]

**WorktreeCreate / WorktreeRemove hooks** [D]
- WorktreeCreate fires for `--worktree`, `EnterWorktree`, subagent `isolation:"worktree"` and bg isolation, replacing git; no matcher; input `{session_id, transcript_path, cwd, hook_event_name, name}`. A command hook prints the absolute path as its last non-empty stdout line; an HTTP hook returns `hookSpecificOutput.worktreePath`; symlinked or `.`/`..` paths are refused; timeout 600 s.
- WorktreeRemove receives `worktree_path`; only the exit code counts and the hook deletes the directory itself; it doesn't fire for subagent or workflow worktrees; its "changed files" check uses git.

**Unverified after S4:** `elicitation`; `request_user_dialog`; multi-select AskUserQuestion; auto-compaction; `rate_limit_event` warning/rejected states; `--fork-session`; `stop_task`; hooks registered via `initialize`; leaf choice on resume; whether `now` hard-aborts tools that can't be backgrounded; `get_usage` field stability; macOS.

## ACP

Sources: [harnessnotes.com/acp](https://harnessnotes.com/acp), the [schema](https://agentclientprotocol.com/protocol/schema). JSON-RPC over stdio. Client calls: `initialize`, `session/new` (**required `mcpServers`**), `session/load` (replays history), `session/resume`, `session/list`, `session/close`, `session/delete`, `session/prompt`, `session/cancel`, `session/set_mode`, `session/set_config_option`. Agent calls: `session/update` (chunks, tool calls with kind/status/locations/diff, plan, commands, mode, compaction), `session/request_permission`, `elicitation/create` (form or URL), `fs/*`, `terminal/*`. No steer or queue mid-turn; no compaction instructions, stats or fork.

| Agent | Adapter | Load / resume | Per-session MCP | Permissions | Usage | Questions |
|---|---|---|---|---|---|---|
| Claude Code | `@agentclientprotocol/claude-agent-acp` 0.94 | yes / yes | stdio, http, sse | yes | tokens + cost | OAuth URL only |
| Pi | `pi-acp` 0.0.34 (wraps RPC; forks) | yes / no | ignored | dialogs only | context % | select/confirm |
| Codex | `codex-acp` | yes / yes | stdio, http | yes | yes | — |
| OpenCode | `opencode acp` | yes / yes (2.x) | stdio, http | yes | yes | `elicitation/create` |
| Cursor | `agent acp` | yes / no | yes | yes + `cursor/ask_question` | no | yes |

Cursor's ACP sessions are separate from its terminal chats, so attach varies by agent.

## jj

- **Workspace names and roots** [L] (2026-11-16, Linux, jj 0.47.1, disposable repos; `crates/demi-daemon/tests/workspace.rs`): `jj --ignore-working-copy workspace list -T 'name ++ "\t" ++ root.absolute() ++ "\n"'` lists each name with its absolute root, so a name reused at another path can be told apart. `workspace forget --ignore-working-copy` unregisters a hand-deleted workspace without snapshotting the owner's checkout.
- **Repository identity** [L] (2026-10-30, Linux, jj 0.46.0, disposable repos): `jj root` / `jj workspace root` name the current workspace, not the owning checkout. The owning checkout has a `.jj/repo` directory; `jj workspace add` writes a `.jj/repo` text pointer (observed `../../repo/.jj/repo`). Canonicalizing the directory or resolved pointer identifies the repo across symlinks, subdirectories and workspaces. This is the installed layout, not a stable guarantee.
- **Staleness** (jj 0.46.0, 2026-11-04): rewriting a workspace's working-copy commit from another workspace with a tree change makes every jj command there fail "The working copy is stale (not updated since operation <op>)"; a describe alone doesn't. `workspace update-stale` with unsnapshotted edits prints "Concurrent modification detected" and keeps them in a separate commit with the old change id.
- `jj workspace add` refuses `--ignore-working-copy` (jj 0.46).
- macOS and other jj versions are not revalidated.

## Crates and libraries

| Use | Choice (checked 2026-10-22/23 unless S5b, 2026-10-24) | Notes |
|---|---|---|
| TUI | ratatui 0.30.2 + crossterm 0.29.0 | The TUI owns the backend; `demi-render` depends on neither crossterm nor tokio. |
| Async, process | tokio 1.54, nix 0.31 | The shim uses nix (process, signal, fs, user), tokio `current_thread` and serde_json: 28 crates (S2b). |
| Registry | rusqlite 0.40 (bundled) | |
| Paths | etcetera 0.10, `base_strategy::Xdg` | `~/.config`, `~/.local/state` on both OSes; not `dirs` (`~/Library` on macOS). |
| Notifications | notify-rust 4.18 | zbus on Linux; `mac-notification-sys` on macOS compiles Objective-C in `build.rs` (needs Xcode CLT; can't be checked from Linux) and borrows a bundle id from a detached CLI. |
| Clipboard | arboard 3.7 (`wayland-data-control`, pure-Rust `wayland-backend`) plus OSC 52 | A Wayland clipboard from headless demid is unreliable, so the TUI owns it. OSC 52 through zmx over SSH to kitty: owner-verified 2026-11-16 (manual `printf`). |
| MCP server | rmcp 3.7 (official) | Chosen for `demi mcp` (ROADMAP M4); not a dependency yet. |
| ACP | `agent-client-protocol-schema =1.12.0` (types only; default features off, `schemars`) | The `agent-client-protocol` connection runtime is not used. |
| Schema export | schemars → JSON Schema (`schema/`), from which the bridge's TS types are generated | |
| Markdown + wrapping | `tui-markdown =0.3.12`, `pulldown-cmark =0.13.5` (default features off), `unicode-width =0.2.2`, `unicode-segmentation =1.13.3` | S5b pins. `tui-markdown` calls itself an experimental PoC. |
| Highlighting | `syntect =5.3.0` + `two-face =0.5.2+bat-0.26.1`, pure-Rust `fancy` (owner) | Onig is faster on first grammar use but needs a C compiler; fancy excludes some grammars. S5b recommended Onig. |
| Diff | `similar =3.2.0` (`std,text`) | Demi owns the unified-diff gutter. |
| Mermaid | `merman =0.9.2` (ASCII flowchart + sequence, `png`) | `OverflowPolicy::Error` (`Fallback` gave a ~200-line key/value dump). `png` pulls `merman-render`/`merman-export` → `resvg`/`usvg 0.47.0`, `tiny-skia 0.12.0`, `fontdb 0.23.0` (system fonts; parses fontconfig on Linux), `rustybuzz`, `ttf-parser`: 25 lockfile packages, no system libraries. |
| Images | `image =0.25.10` (png, jpeg, gif, webp, bmp), `base64 =0.22.1`; kitty protocol code is Demi's | `image` was already in the graph via arboard. `ratatui-image` doesn't fit: Demi needs placeholder rows inside pre-wrapped `Line`s and its own pre-crossterm detection. |
| Editor | `helix-core` git tag `25.07.1` (MPL-2.0; crates.io `helix-*` 0.0.0 are placeholders; releases ~twice a year, none in over a year) | ~150 crates (192 with build deps), including `tree-house` (C runtime via `cc`), `url`/ICU, `nucleo`, `helix-loader` (build.rs runs `git rev-parse`); pins `unicode-width =0.1.12`. +40 s cold debug build, +2.9 MB stripped. Free from helix-core: grapheme stepping, word classes, `move_vertically`, `Selection`/`Transaction`/`History`, `select_on_matches`, `textobject_word`. Demi owns keymap, `x`, `>`/`<`, `C`, `o`/`O`, `n`/`N`, `gw` labels, soft wrap, rendering (keymaps live in `helix-term`, not embeddable). No Helix-style ratatui widget exists. |
| Build caches | Cargo `target-dir` | A `target-dir` shared across jj workspaces of one repo was dropped (2026-10-25): Cargo reused another workspace's compiled crate when the local source was older (reproduced: workspace B's binary printed A's output). |
| PTY preview (only if needed) | tui-term 0.3.4 + vt100 0.18.1 / portable-pty 0.9 | |
| Claude types | own serde | `claude-agent-sdk-rs` 0.6, `cc-sdk` 0.8: low adoption, reference only |

**Rejected:** termimad (not ratatui-native); md-tui (AGPL); edtui and ratatui-textarea (Vim model); TS stacks: pi-tui with Pi components (Pi coupling, ~1 s and 130 MB import), OpenTUI (Bun or Node ≥26.4 FFI, pre-1.0), Ink (no markdown, diff or editor).

**tui-markdown internals for copy provenance** (static, pinned source, 2026-11-09). 0.3.12 takes string input, with no source-map API. `text()` makes owned spans; `soft_break()` emits an unstyled borrowed `" "`. `renderer/table.rs` wraps each cell's content in separate padding and border spans; its optional width wraps cells and elides boundary whitespace (whole graphemes tested with `char::is_whitespace`, so space plus combining mark survives). The wrapped-cell path calls ratatui-core 0.1.2 `Span::styled_graphemes`, which drops graphemes with control characters, tabs included; the natural-width path keeps the spans. Version-specific: re-check and rerun the copy regressions when bumping the pin.

## Release profile (2026-11-07, Linux)

Rust 1.96.1, `cargo build --release --locked -p demi` in the `demi-media` workspace (before mainline integration), one target dir per variant; single sequential builds (session `53107344-…`, `sizes.sh`/`sizes.log`).

| Profile (all opt-level 3, unwinding) | Binary bytes | After external strip | Build seconds |
|---|---:|---:|---:|
| Cargo defaults | 43,323,160 | 35,787,000 | 1106 |
| Strip symbols | 35,788,664 | 35,788,408 | 439 |
| Strip + thin LTO | 35,789,432 | 35,789,176 | 352 |
| Strip + fat LTO | 31,033,528 | 31,033,272 | 543 |
| Strip + fat LTO + one codegen unit | 29,417,368 | 29,417,112 | 525 |

The last is 32.1% smaller than the unstripped default and 17.8% smaller than the externally stripped one; thin LTO gave nothing. Timings are not a controlled benchmark (the script piped through `tail` without `pipefail`); no runtime or macOS measurement; not measured on the combined mainline tree. Cargo's [profile reference](https://doc.rust-lang.org/cargo/reference/profiles.html) documents strip, LTO and the defaults (`opt-level = 3`, `panic = "unwind"`, 16 codegen units).

## Thinking color (2026-11-05, static)

- Path: `demi-render::tool::thinking_lines` → `TranscriptView::layout` → the TUI's unstyled `Paragraph` → ratatui's crossterm backend. `ratatui-crossterm` 0.1.2 maps `Color::Gray` to crossterm `Grey`, which crossterm 0.29.0 emits as `38;5;7`: ANSI slot 7, not a fixed gray.
- The owner's kitty theme (Rosé Pine Dawn) sets `foreground`, `color7` and `color15` to purple `#575279` on `#faf4ed`, with `dim_opacity 0.75`; `Reset` would keep that purple too.
- `Indexed(248)` (`38;5;248`) is the standard neutral ramp gray `#a8a8a8`; no inspected kitty config overrides it.
- Configuration and source only: the live palette wasn't queried; DIM blending, SSH clients and macOS are unverified.

## Editor and terminal input (2026-11-04, Linux; source checks and disposable PTYs)

- crossterm 0.29.0 `event/sys/unix/parse.rs`: legacy `0x08` decodes as `Char('h') + CONTROL`, `0x7f` as Backspace; kitty CSI-u 127 is Backspace with Press/Repeat/Release. A Demi PTY submitted `KEEPxyz` unchanged after three BS bytes (versus `KEEP` after three DEL) before the fix. No capture shows what the owner's iOS SSH client sends when a key is held.
- Installed Helix 25.07.1 (`a05c151b`), isolated HOME, LSP off: `gw` candidates, Normal selection and Select extension matched Demi's probe. Pi helix-mode differs (current-word, proximity, move-only) and is not the spec. The missing-prefix dead end at exact alphabet-group boundaries comes from pinned `helix-term/src/commands.rs` (`outer > labels.len()`). Regressions: `crates/demi-tui/src/editor/tests/gw.rs`, TUI PTY tests, [DIVERGENCES](../crates/demi-tui/src/editor/DIVERGENCES.md).

## Portability (S2b; Linux build, Apple targets type-checked)

| Need | Portable API/crate | Residual risk |
|---|---|---|
| Detach | `nix::unistd::{fork, setsid}` | fork before the runtime exists (done) |
| Lifetime lock | `nix::fcntl::Flock` | weak on NFS homes; state is local by default |
| Process group / signals | std `process_group`, `nix::sys::signal::{kill, killpg}` | grandchildren that `setsid` themselves escape |
| Peer credentials | `tokio::net::UnixStream::peer_cred()` | std's is unstable; nix gates SO_PEERCRED/getpeereid by OS |
| CLOEXEC pipe | `std::io::pipe` (Rust 1.87+) | `nix::unistd::pipe2` isn't on Apple targets |
| Socket path | one 103-byte limit, `/tmp/demi-$UID/s/<id>.sock` | systemd-tmpfiles should skip live sockets (untested); macOS `periodic` unverified |
| Notifications, clipboard, paths | notify-rust, arboard, etcetera | see crates |
| kitty tabs | `kitty @ launch --type=tab` | needs `allow_remote_control` plus `listen_on` |
| zmx | external binary | macOS unverified; its daemon has the same cgroup exposure as S2c |
| Surviving a stopped terminal unit | none portable (Linux `systemd-run` could) | accepted (owner) |

None needs `cfg(target_os)`.

## Terminal tools

**zmx 0.8.1** (S3 [L], Linux): a session persister on libghostty-vt claiming kitty-graphics compatibility. Default socket dir `$XDG_RUNTIME_DIR/zmx`, relocatable with `ZMX_DIR`.
- `zmx attach [--labels k=v] <name> <cmd…>` (no `--`) creates a session; with stdin from `/dev/null` (or captured pipes) the client exits 0 at once and the command runs in a PTY. `zmx attach <name>` from a terminal redraws. `zmx list` shows `name=… pid=… clients=N … cmd=… <labels>` and exits 0 with no sessions (verified 0.8.1).
- **`ZMX_SESSION` hazard:** inherited inside zmx, `attach` tries to switch the current client and fails (`session "…" does not exist`).
- `ctrl+\` (0x1c) detaches (client exits 0, session survives); `ZMX_NO_DETACH_KEY` disables it; `zmx detach` detaches all. `zmx send <name> "$(printf 'text\r')"` types; `zmx history <name>` dumps the screen.
- **Exit:** a session disappears within ~1 s of its command exiting. `zmx wait` then exits **1** ("1 session(s) disappeared before completing"), losing the code; only `$ZMX_DIR/logs/<name>.log` remains. `zmx run <name> -d cmd` types into a login shell instead (real code in `wait`/`list`, but the shell outlives the command).
- Interactive Pi consumes Ctrl+C typed through zmx without exiting; Pi retitles itself `pi`, so its `--session` argv is visible only on its parent (dogfood [L]).
- Closing the terminal while attached left the session running, and `zmx attach` from a new terminal reached it (dogfood [L]).
- macOS: release tarballs `macos-aarch64`/`macos-x86_64`, `brew install neurosnap/tap/zmx`; not run on a Mac.

**kitty:** `kitty @ launch --type=tab|window --cwd <dir> …` requires `allow_remote_control`.

### Kitty graphics (2026-11-07)

Static reading and tests; **nothing observed in a live terminal**. Sources: kitty 0.44.0's bundled `graphics-protocol.html` and `rowcolumn-diacritics.txt`, Pi 1.5.0's installed `dist`, merman 0.9.2's source.
- **Detection:** send `ESC_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA ESC\` then `ESC[c`. A supporting terminal answers `ESC_Gi=31;OK ESC\` before its DA1 reply; DA1 alone means no support. `a=q` stores nothing; `q=2` suppresses all replies. crossterm 0.29.0's Unix parser doesn't recognize APC: a late reply becomes Alt+_ plus ordinary keys.
- **Unicode placeholders** (kitty ≥ 0.28): `a=T,U=1,c=,r=` creates a virtual placement; U+10EEEE cells carry diacritic row and column plus an optional id-high-byte diacritic; the id's low byte is a 256-colour foreground. kitty fits the image into `c`×`r` cells keeping aspect. Only `d=i/I/r/R/n/N` deletes remove virtual placements. Direct transmission is base64 in ≤ 4096-byte chunks (`m=1` on all but the last).
- Entering the alternate screen clears its images, as does `ESC[2J`; whether `ESC[2J` drops virtual placements isn't stated.
- **Assumed, not checked:** Ghostty draws Unicode placeholders; WezTerm and Konsole implement parts but likely not placeholders; zmx 0.8.1's binary contains `TERM=xterm-256color` (a guess: the TERM it sets, which would keep Demi-inside-zmx text-only); tmux answers DA1 itself.
- **Pi 1.5.0** (static, `pi-ai` `types.d.ts`, `dist/core/tools/read.js`, `dist/utils/image-resize-core.js`): `ImageContent {type:"image", data (base64), mimeType}`; user `content` is a string or text/image blocks; `read` of jpg/png/gif/webp/bmp returns a text note plus an image block; images are resized to ≤ 2000×2000 and 4.5 MB of base64. Fixture `pi-1.5.0-crafted-images.jsonl` is crafted from these shapes, not recorded.
- **merman PNG:** `RenderRequest::png` with `PngRequest {svg, options}`; without a font context `merman-export` loads the system font database once per process. A 4-node flowchart rendered 623×187 px at scale 1 in 128 ms including font loading (release, Linux). Stripped probes: ASCII 7.00 MB, plus `svg` 13.03 MB, plus `png` 16.15 MB.
- **`demi` size** (release, Linux x86_64, rustc 1.96.1): 32.69 MB (26.56 MB stripped) before; 33.98 MB (27.64 MB) images-only; 43.32 MB (35.78 MB) with Mermaid PNG (+8.1 MB). A cold release build took 10.5 min on a loaded 4-CPU host.
- **Unverified live:** display, placement, scroll clipping, resize deletion and re-sending after attach/`$EDITOR` in kitty or Ghostty; the query over SSH or under zmx; Termius; macOS (including Mermaid font discovery).

## Spike findings

M0 spike code and reports are in jj change `rsxmxkny` (commit `6e03f31d`); S3 recordings remain in `fixtures/pi/`; S4 recordings are not retained in the checkout.
- **S1: TS rendering with Pi components** (pi-tui 1.4.0, Node 26.11). Rejected as architecture; kept as visual reference. Rendered Pi and converted Claude transcripts offscreen. Lessons: Claude Edit results carry no diff; make paths cwd-relative; strip the Read gutter; tables and fences render raw until closed while streaming; always close tool items; a live edit preview that reads the file misleads once applied. Importing Pi's root cost 0.9–1.3 s and ~130 MB.
- **S2: Node shim** (Linux 6.19). The child survived a daemon `kill -9`; replay resumed at seq + 1 with no gaps; 2 MiB and U+2028/2029 records arrived byte-identical; setsid survived SIGHUP/SIGKILL to the launcher's group; a 148-byte socket path failed with EINVAL. Idle 51 MB. `kill -9` on the shim gives the child EOF and leaves no exit file.
- **S2b/S2c: native shim, unit survival, portability** (rustc 1.99, systemd 258). The Rust shim (565 lines, 577 KB) passed 43/43 checks over 6 runs with zero `cfg`; checks pass for `aarch64-`/`x86_64-apple-darwin`. Idle RSS 1.5 MB (peak 5.5 MB with a 2 MiB record); 3M records ingested in 4.7 s, replayed in 1.17 s. Historical results for the removed `demi-shim` crate, not verification of the replacement process guard. **S2c:** `setsid` doesn't change cgroup: `systemctl --user stop` of the launching scope, or exit of a launching *service*, kills shim and child; killing only the launcher doesn't. GNOME/KDE run apps in `app-*.scope` (low risk); some uwsm, app2unit and `systemd-run` setups run them as services. Check with `cat /proc/$(pgrep -x kitty | head -1)/cgroup`. macOS launchd reparenting unverified.
- **S3: Pi live RPC, extension UI, zmx attach** (Pi 1.2.0, zmx 0.8.1). RPC → zmx-attached TUI → RPC kept continuity (`get_messages` returned seed plus attached turn; a new headless prompt recalled both). Not exercised: `/resume`, `/fork`, `/tree`, kitty graphics, macOS.
- **S4: Claude Code live** (2.1.310, ~$0.08 at haiku list price, on the subscription). Left a trust entry for `/tmp/demi-s4-handoff` in `~/.claude.json` and transcripts under `~/.claude/projects/-tmp-demi-s4-*`, kept by the owner; bg sessions removed.
- **S5: Codex render extraction** (rustc 1.99). Codex's markdown/wrap/highlight/diff could be vendored (~12.9k lines); the owner rejected vendoring. Its fixtures live in `demi-render`'s tests.
- **S6: input editor on helix-core** (then the `demi-editor` crate, now private `demi-tui::editor`). 58 cases passed; five Pi-spec conflicts were ignored. The owner chose Helix as the authority; remaining differences are in [DIVERGENCES](../crates/demi-tui/src/editor/DIVERGENCES.md).

### S5b: pinned render crates

A research prototype (2026-10-24) that chose the crate stack; `demi-render` is its successor. No usable published OpenAI Codex TUI/markdown/Mermaid/diff crate was found among those surveyed.
- `tui-markdown` at widths 100 and 40: boxed tables; narrow tables grow tall; links show URLs, not OSC 8; quote continuations and nested fences have styling gaps. Merman flowchart renders at 100 but falls back at 40; sequence renders at both.
- Streaming re-renders the **full document** per update and reports only a conservative stable prefix before a top-level blank line (candidates containing `[` are held). 1/9-byte streams matched one-shot output; cross-fence footnote numbering is limited.
- Measurements (Linux x86_64, rustc 1.96.1, 4 CPUs; one release build per backend):

  | Engine + merman | Clean release | Stripped demo | Host packages (normal / build) | First TypeScript grammar |
  |---|---:|---:|---:|---:|
  | onig | 104.951 s | 10,015,136 B | 163 / 171 | 23.49 ms |
  | fancy | 107.865 s | 11,471,168 B | 166 / 170 | 286.81 ms |

  First-use timing is one process (shared syntax-set load, then grammar compile). Other first grammars, onig/fancy: Rust 7.70/31.75 ms, Python 4.31/42.88 ms, shell 3.11/44.17 ms. two-face's fancy set excludes some grammars (PowerShell, Sass, ARM Assembly, Babel JavaScript).
- Not validated on Mac, kitty or zmx.
