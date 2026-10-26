# Reference: external facts Demi depends on

These are recorded facts with evidence. Design decisions live in [DESIGN.md](DESIGN.md). Harness facts were checked on 2026-10-22/23; the S5b crate survey and prototype were recorded 2026-10-24. When a harness version changes, re-check the facts here and rerun codec fixtures. **[L]** marks an observation from the existing S3/S4 live spikes or the original session's recorded trust follow-up; this recovery made no new live calls or fixtures.

## Pi RPC (Pi 1.2.0)

Sources: the installed docs `@earendil-works/pi-coding-agent/docs/{rpc,rpc-commands,rpc-extension-ui,json,session-format,sessions,mcp}.md` (npm latest was 1.4.0 at the time), and S3 ([RESULT](../spikes/s3-pi-live/RESULT.md), model `openai-codex/gpt-6-luna`, thinking minimal).

**Transport**
- `pi --mode rpc [--session <path|id>] [--session-dir <dir>] [--model …] [--name …]` runs a long-lived child process.
- stdin carries commands. stdout carries responses, events and extension UI requests. stderr carries diagnostics only.
- The stream is strict JSONL: split **only on LF**, never on U+2028/2029 (Node's `readline` gets this wrong).
- Read stdout continuously, because Pi honours backpressure and stalls.
- Closing stdin means an orderly shutdown (rc 0 within 0.2 s, even with a dialog pending [L]).
- Commands take an optional `id`, and the response echoes it. Events carry no id, except `bash_execution_update`.

**Session path** [L]
- `--session /x/new/agent.jsonl` uses **exactly that path**, even when neither the file nor its directory exists; `get_state.sessionFile` echoes it at once.
- The file is written **lazily**: nothing exists after `get_state`, or after closing without a prompt. It appears (header, `model_change`, `thinking_level_change`, system and user messages, with the parent dir created) when the first prompt's user `message_end` arrives. After that, entries are appended as each completes.
- Before the first prompt, `sessionId` is random per launch; reopening the path after a turn keeps the header id.
- `--session-dir D --session-id <id>` names the file `D/<ISO-ts>_<id>.jsonl`, so the path isn't predictable before `get_state`. `--session-id` can't be combined with `--session`.

**Commands**

| Need | Command |
|---|---|
| Work | `prompt {message, images?, streamingBehavior?}` → `data.disposition` ∈ started / queued / handled. **Busy without `streamingBehavior`** → `success:false`, "Agent is already processing. Specify streamingBehavior ('steer' or 'followUp')…". `"followUp"` queues a follow-up; **any other non-empty value (even `"now"`) is steer**. Idle: ignored, disposition `started`. [L] |
| Steer / queue | `steer {message}`, `follow_up {message}`. **Idle:** both return `queued` and **don't start a run**. The next `prompt` starts a run whose first model call receives the prompt *and* the queued steers together, so there is one reply, to the last steer (`pi-rpc-queue-abort`: prompt P1 plus steer S1 got only "S1"); each queued follow-up then gets its own turn and reply. (Corrected 2026-10-24 from the recording; this line had said every message got its own reply.) **Busy:** steers go after the current tool batch, one per turn (`steeringMode: one-at-a-time`), then follow-ups one per turn. [L] |
| Interrupt | `abort`: the bash tool ends at once ("Command aborted", `isError`); the assistant message ends `stopReason:"error"`, `errorMessage:"This operation was aborted"`; then `agent_end`, `agent_settled{aborted:true}`, and only then the `abort` response (about 8 ms). **Queued follow-ups are not run**: they stay pending and go out with the next prompt. (Conflict: Pi 1.2.0's `docs/rpc-commands.md` says `abort` "continues queued messages when they remain in the session". Demi always sends `clear_queue` before `abort`, so the difference doesn't matter today; re-check against a live run.) `clear_queue` returns `{steering:[…], followUp:[…]}` (texts) and emits an empty `queue_update`. [L] |
| State | `get_state` → model, thinkingLevel, isStreaming, isCompacting, sessionFile, sessionId, sessionName, messageCount, pendingMessageCount (works mid-turn [L]) |
| Stats | `get_session_stats` → tokens {input, output, cacheRead, cacheWrite, total}, cost, `contextUsage {tokens, contextWindow, percent}` (null right after compaction). Answers mid-turn in about 1 ms, with `contextUsage` present. [L] |
| History | `get_messages`, `get_entries`, `get_tree`, `get_last_assistant_text` |
| Context | `compact {customInstructions?}`, `set_auto_compaction`, `set_auto_retry` |
| Model | `set_model`, `get_available_models`, `set_thinking_level` |
| Commands | `get_commands` → extension commands, prompt templates and skills (15 with the owner's defaults, 7 with `--no-extensions` [L]). Run one with `prompt "/name"`. Built-in TUI commands are unavailable. |
| Session | `new_session {parentSession?}`, `switch_session`, `fork`, `clone`, `set_session_name`, `export_html` |

**Entry hydration (static check, ticket 17; not a new live observation).**
Installed Pi 1.2.0 `docs/rpc-commands.md` (`get_entries`),
`docs/{session-format,message-types,sessions,compaction}.md`,
`dist/modes/rpc/{rpc-mode.js,rpc-types.d.ts}`, and
`dist/core/session-manager.js` agree:
- `get_entries{since?: string}` → `{entries: SessionEntry[], leafId: string|null}`.
  Entries exclude the header and retain append order, including abandoned
  branches and messages before compaction. `leafId` is independent of that order.
- `since` is exclusive: the handler finds its id in `getEntries()` and returns
  `slice(index + 1)`. Unknown id fails with `Entry not found: <id>`; it does not
  silently fall back to all entries. There is no `limit`/reverse query.
- `getBranch()` walks raw `parentId`s to the root; context projection is a
  different API, honoring compaction and `context_edit`. A raw compaction entry
  has `summary`, `firstKeptEntryId`, `tokensBefore`; it does not delete history.
- Entry timestamps are ISO strings; nested message timestamps are Unix ms.
- Every append moves the leaf to the new entry (`session-manager.js`), and
  loading a session sets the leaf to the last entry. Navigation alone
  (`branch`/`resetLeaf`, `/tree`) is not saved.

**Events**
- `message_update`, whose `assistantMessageEvent` carries `text_delta`, `thinking_delta`, `toolcall_delta`, and so on.
- Tool execution start, update and end.
- `queue_update{steering[], followUp[]}` on every queue change, with the full queue text [L].
- `compaction_start` and `compaction_end`. Retry events.
- `agent_end{messages, willRetry}` carries the run's messages, system message included (12 KB for a 6-message run) [L].
- `agent_settled{aborted}`: Pi won't continue on its own. In every S3 run it arrived in the same millisecond as `agent_end`; no retry or compaction case separated them [L].
- `entry_appended`.
- A session's first run emits a `message_end` with `role:"system"` (the system prompt sections) [L].
- **Extension-side only** (seen by an extension, not on RPC stdout): `session_start{reason: startup|reload|new|resume|fork, previousSessionFile?}` and `session_shutdown{reason: quit|reload|new|resume|fork, targetSessionFile?}` on every session switch (Pi 1.2.0 `extensions/types.d.ts`). `session_start` has **no** `sessionFile` field: an extension reads the active file from `ctx.sessionManager.getSessionFile()`, as Demi's M1 bridge did before ticket 25 removed it; `/clone` reports `fork` [L]. `resume` and the `/fork` command weren't exercised live.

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

**Memory and startup** [L] (pi process tree after 15 s idle)

| Launch | Ready (`get_state`) | Idle RSS |
|---|---|---|
| owner's default extensions | 2.40 s | 164.5 MiB |
| `--no-extensions` | 1.64 s | 105.8 MiB |
| `--no-extensions -e rpiv-ask-user-question` | 1.98 s | 113.6 MiB |

**Not available**
- Attaching a TUI to a running RPC process.
- Any transport other than stdio.
- Per-session MCP selection by flag. Pi's native MCP uses `pi mcp add`; per-process scoping is unknown.
- A flag to disable a single extension. `--no-extensions` plus an explicit `--extension` list is the only option.

## Owner's Pi extensions (`~/code/pi-extensions`, about 20k lines of TS, against Pi 1.2.0)

| Extension | Headless under Demi | Demi uses it as |
|---|---|---|
| **subagent** (`/vibe`) | Works, but nests a second orchestrator | **The prototype.** Tools `subagent`, `subagent_send`, `subagent_wait`, `subagent_list`, `subagent_kill`. Results are pushed to the director, capped at 16 KiB. Cache warming is off for idle workers. No replay on restart. Agent files `~/.pi/agent/agents/*.md` become profiles. `rpc.ts` hardening: LF-only, an 8 MiB record cap, skip huge `agent_end`, a stderr tail, TERM→KILL. `fake-rpc.ts` is the model for the fake harness. `environment.ts` holds the env-provider registry. |
| **mcp** | Works. The `/mcp` panel is `custom()`, so it is TUI-only. Emits an empty `setStatus{statusKey:"mcp"}` at startup and after tool calls [L]. | One `mcp` proxy tool. Servers are off by default. Children receive `PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT = {version:1, servers:[{name, identity}]}` (no credentials). `identity = sha256(JSON.stringify([command,args,env,cwd,url,headers,auth]))[:16]`, which depends on key order; porting it would need `serde_json/preserve_order`. Catalog: `~/.pi/agent/mcp.json` plus `<cwd>/.mcp.json` (the project wins). |
| **helix-mode** | Irrelevant | About 1.9k lines subclassing Pi's `CustomEditor`. Historical UX reference for Normal/Insert/Select, `gw` labels, search and tool-row navigation; real Helix, not this best-effort extension's quirks, is authoritative for `demi-editor` (Q24). |
| **rpiv-ask-user-question** (third party) | Works through `rpc-fallback.ts`, as sequential select/input dialogs [L]: select options read `"1. red — Choose red."` plus `"3. Type something."` (which opens an input titled `…\n\nType your answer:`); multi-select becomes an input with numbered options in the title and placeholder `"1,3"`. The tool result's `details.answers[]` holds `kind` option/custom/multi. Lost: previews, real multi-select and tabbed review. Prints one stderr warning about `typebox` peerDependencies. Its dialog passes no abort `signal`. | Becomes a sequence of inbox requests. |
| **builtin-rows**, `shared/tool-row.ts` | Renderers don't run headless | The compact row style: `name <state> <params…> → <summary>`, expanded on demand. |
| **todo** | The widget arrives as `setWidget` | A widget in the agent view. |
| **notify** | Skips itself outside the TUI | Superseded by Demi notifications. |
| **pane-control** | Breaks with no terminal. It reads inherited `KITTY_*` env; in S3 it printed "kitten @ ls did not respond" only in the TUI, and nothing headless [L]. | Exclude it from headless workers. |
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
- **[L]** S4, live ([RESULT](../spikes/s4-claude-live/RESULT.md)): `claude -p` with the stream flags below, `--model haiku --effort low`, subscription OAuth, the owner's normal `~/.claude` config, disposable git repos under `/tmp/demi-s4-*`;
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

## Crates and libraries

| Use | Choice (version checked 2026-10-22/23 unless marked S5b; S5b survey dated 2026-10-24) | Notes |
|---|---|---|
| TUI | ratatui 0.30.2 + crossterm | TUI owns the terminal backend. The S5b standalone demo uses crossterm; the proposed `demi-render` library must depend on neither crossterm nor tokio. |
| Async, process, IPC | tokio 1.54, nix 0.31, interprocess | The shim uses nix (process, signal, fs, user), tokio `current_thread` (rt, net, io-util, process, sync, time) and serde_json: 28 crates (S2b). |
| Registry | rusqlite 0.40 (bundled) | |
| Paths | etcetera 0.10, `base_strategy::Xdg` | `~/.config`, `~/.local/state` on both OSes. Not `dirs` (returns `~/Library` on macOS). |
| Notifications | notify-rust 4.18 | zbus on Linux; `mac-notification-sys` on macOS compiles Objective-C in `build.rs` (needs Xcode CLT; can't be cross-checked from Linux) and borrows a bundle id from a detached CLI. |
| Clipboard | arboard 3.7 | The TUI owns it; a Wayland clipboard from a headless demid is unreliable. |
| MCP server | rmcp 3.7 (official) | |
| ACP | `agent-client-protocol-schema =1.12.0` (types only; default features off, `schemars`) | Demi's vocabulary (owner, default R); used in `demi-protocol` since M1 ticket 02. The `agent-client-protocol` 3.5.0 connection runtime is not used. |
| Schema export | schemars → JSON Schema → TS for `bridge/` | |
| Markdown + wrapping | `tui-markdown =0.3.12` (default features off), `pulldown-cmark =0.13.5` (default features off), `ratatui =0.30.2`, `unicode-width =0.2.2`, `unicode-segmentation =1.13.3` | S5b exact-pin proposal. `tui-markdown` is a self-described experimental PoC; see S5b snapshots/quality limits. |
| Highlighting | `syntect =5.3.0` + `two-face =0.5.2+bat-0.26.1`, pure-Rust `fancy` backend (owner, Q32) | Both backends work. Onig is faster on measured first grammar use but requires a C compiler; fancy has documented grammar exclusions. S5b had recommended Onig; the owner chose fancy. |
| Diff | `similar =3.2.0`, default features off (`std,text`) | No ratatui coupling; Demi owns the unified-diff gutter. |
| Mermaid | `merman =0.9.2`, default features off, ASCII flowchart + sequence | Owner preference; use `OverflowPolicy::Error` and notice/source fallback on parse, unsupported-family or width errors. S5b details the API and limits. |
| Images | Not in the M1 markdown/diff stack | Image previews remain later scope; no S5b crate recommendation. |
| Editor | `helix-core` git dependency at tag `25.07.1` (MPL-2.0, file-level copyleft; crates.io `helix-*` 0.0.0 are placeholders; releases about twice a year, none in over a year). About 150 crates (192 with build deps), including `tree-house`, whose C runtime builds via `cc` (no grammars; no feature drops it), `url`/ICU, `nucleo`, `chrono`, `encoding_rs`, `imara-diff`, two regex engines, and `helix-loader` (build.rs runs `git rev-parse`). It pins `unicode-width =0.1.12`, so 0.1 and 0.2 both build. +40 s cold debug build (helix-core alone: 62 s debug, 129 s release), +2.9 MB stripped. | Free from helix-core: grapheme stepping and deletion, `w`/`b`/`e` word classes, `move_vertically`, `Selection`/`Transaction`/`History` (multi-cursor edits, grouped undo), `select_on_matches`, `textobject_word`. Owned: keymap and dispatch, `x`, `>`/`<`, `C`, `o`/`O`, `n`/`N`, `gw` labels, soft wrap, rendering, prompt (keymaps live in `helix-term`, which can't be embedded). No Helix-style ratatui widget exists (edtui, tui-textarea, hjkl-*, vimrealm are Vim/Emacs). |
| PTY preview (only if needed) | tui-term 0.3.4 + vt100 0.18.1 / portable-pty 0.9 | |
| Claude types | own serde | `claude-agent-sdk-rs` 0.6 and `cc-sdk` 0.8: low adoption, reference only |
| systemd scopes | Not used | Owner accepts the S2c cgroup teardown risk; no Linux-only wrapper. |

**Rejected or out of scope:**
- termimad: not ratatui-native;
- md-tui: AGPL;
- edtui and ratatui-textarea: Vim model, no Helix;
- TS options: pi-tui with Pi components (Pi coupling, about 1 s and 130 MB import), OpenTUI (needs Bun or Node ≥26.4 FFI, pre-1.0), Ink (no markdown, diff or editor; poor at streaming).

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
| Surviving a stopped terminal unit | none portable | Linux-only `systemd-run` could escape the unit | Owner accepts the risk; no Linux-only wrapper (Q23). |

## Terminal tools

- **zmx 0.8.1** (S3 [L], Linux): a session persister on libghostty-vt that claims kitty-graphics compatibility. Default socket dir `$XDG_RUNTIME_DIR/zmx`, relocatable with `ZMX_DIR`.
  - `zmx attach [--labels k=v] <name> <cmd…>` (no `--`) creates a session; with stdin from `/dev/null` the client exits 0 at once and the command keeps running in a PTY. `zmx attach <name>` from a terminal redraws the screen. `zmx list` shows `name=… pid=… clients=N … cmd=… <labels>`.
  - **`ZMX_SESSION` hazard:** when inherited (the caller is itself inside zmx), `attach` tries to switch the current client and fails (`session "…" does not exist`). Unset it.
  - `ctrl+\` (0x1c) detaches: the client exits 0 and the session survives. `ZMX_NO_DETACH_KEY` disables the key; `zmx detach` detaches all clients.
  - `zmx send <name> "$(printf 'text\r')"` types into the session; `zmx history <name>` dumps the rendered screen (byte-exact Unicode box drawing, S5).
  - **Exit:** the session disappears within about 1 s of its command exiting. `zmx wait <name>` blocks until then but exits **1** ("1 session(s) disappeared before completing"), losing the exit code; `history` is then gone, only `$ZMX_DIR/logs/<name>.log` remains. `zmx run <name> -d cmd` types into a login shell instead: `wait` returns the real code and `list` shows `ended=… exit_code=…`, but the shell outlives the command and needs `zmx kill`.
  - macOS: release tarballs `macos-aarch64` and `macos-x86_64`, and `brew install neurosnap/tap/zmx`; not run on a Mac.
  - Untested: kitty graphics across reattach; closing the terminal while a client is attached.
- **kitty**: `kitty @ launch --type=tab|window --cwd <dir> …` requires `allow_remote_control`.

## Spike findings

Short outcomes; the facts are folded into the sections above and into DESIGN.

**S1: TS rendering with Pi components** ([RESULT](../spikes/s1-render/RESULT.md); pi-tui and pi-coding-agent 1.4.0, Node 26.11). Rejected as an architecture and kept as the visual reference.
- Pi's components rendered replayed Pi transcripts and a Claude transcript converted in about 90 lines, offscreen, with streaming, no `~/.pi` access and no writes.
- Lessons that carry over: Claude Edit results carry no diff (synthesize a snippet-relative one or use `structuredPatch`); make absolute paths cwd-relative; strip the Read gutter; tables and fences render raw until they close while streaming; tool items must always close; a live edit preview that reads the file misleads once the edit has been applied.
- Costs: importing the Pi root took 0.9–1.3 s and 128–131 MB RSS; pi-tui alone took 125 ms and 62 MB.

**S2: Node shim** ([RESULT](../spikes/s2-shim/RESULT.md), Linux 6.19). All checks passed: the child survived a daemon `kill -9` and the log kept growing; replay resumed at seq + 1 with no gaps; 2 MiB and U+2028/2029 records arrived byte-identical; setsid survived SIGHUP/SIGKILL to the launcher's group; a 148-byte absolute socket path failed with EINVAL. Idle Node shim: 51 MB RSS (59 MB after a 2 MiB record). `kill -9` on the shim gives the child EOF and an orderly exit but leaves no `exit.json`. Its edge cases are folded into DESIGN §4.

**S2b/S2c: native shim, unit survival, portability** ([RESULT](../spikes/s2b-shim/RESULT.md), Linux 6.19, rustc 1.99, systemd 258). The Rust shim (565 lines; nix 0.31, tokio, serde_json; 577 KB binary) passes S2's scenario plus the listed requirements, 43/43 checks over 6 runs, with zero `cfg` attributes; `cargo check`/clippy pass for `aarch64-` and `x86_64-apple-darwin`. Idle RSS 1.5 MB, 1.7 MB after a 2 MiB record (peak 5.5 MB); 3M records ingested in 4.7 s (peak 1.8 MB), replayed in 1.17 s. Not tested: rejecting a different-uid peer. **S2c:** `setsid` doesn't change cgroup membership: a `systemctl --user stop` of the launching scope, or any exit of a launching *service*, kills shim and child (no exit file → `interrupted`); killing only the scope's launcher doesn't. GNOME/KDE put apps in `app-*-<name>-*.scope` (low risk); some uwsm, app2unit and `systemd-run` setups run them as services (agents die with the terminal). Check with `cat /proc/$(pgrep -x kitty | head -1)/cgroup`. macOS launchd reparenting is plausible but unverified.

**S3: Pi live RPC, extension UI, zmx attach** ([RESULT](../spikes/s3-pi-live/RESULT.md), Pi 1.2.0, zmx 0.8.1). Facts in "Pi RPC" and "Terminal tools". Handoff RPC → zmx-attached TUI → RPC kept transcript continuity (`get_messages` returned seed + attached turn, and a new headless prompt recalled both). The five scrubbed fixtures (now in `fixtures/pi/`) were approved for commit by the owner on 2026-10-24 (Q26). Not exercised: `/resume`, `/fork`, `/tree`; kitty graphics; macOS.

**S4: Claude Code live** ([RESULT](../spikes/s4-claude-live/RESULT.md), 2.1.310, about $0.08 at haiku list price on the subscription). Facts in "Claude Code headless". The thirteen scrubbed fixtures (still in `spikes/s4-claude-live/fixtures/`, to move to `fixtures/claude/` in M4) were approved for commit by the owner on 2026-10-24 (Q26). Side effects on the owner's machine: a trust entry for `/tmp/demi-s4-handoff` in `~/.claude.json`, and disposable transcripts under `~/.claude/projects/-tmp-demi-s4-*`; bg sessions were removed with `claude stop`/`claude rm`. The owner chose to leave the remaining trust entry/transcripts in place (Q27); this reconciliation did not clean them up.

**S5: Codex render extraction** ([RESULT](../spikes/s5-render/RESULT.md), rustc 1.99, 4 cores). Historical extraction and visual baseline only: the experiment showed Codex's markdown/wrap/highlight/diff code could be vendored, with a thin Demi layer. Its snapshots remain useful; the owner rejected vendoring, and this is not the product dependency recommendation. The original spike evidence is unchanged. S5's figures use a different toolchain/method from S5b and are not a controlled comparison.

### S5b: pinned render crates

([RESULT](../spikes/s5b-render-pinned/RESULT.md), [detailed survey](../spikes/s5b-render-pinned/SURVEY.md)). This is a standalone research prototype, not product code. Exact-pinned proposal: ratatui 0.30.2; tui-markdown 0.3.12 (default features off); pulldown-cmark 0.13.5; syntect 5.3.0 + two-face 0.5.2 (`0.5.2+bat-0.26.1` in the lockfile); similar 3.2.0 (`std,text`); merman 0.9.2 (default features off, `ascii`, `diagram-flowchart`, `diagram-sequence`); unicode-width 0.2.2 and unicode-segmentation 1.13.3. One syntect backend: the owner chose pure-Rust `fancy` (Q32). The standalone demo uses crossterm; the proposed `demi-render` library has no crossterm or tokio. S5b found no usable published OpenAI Codex TUI/markdown/Mermaid/diff crate among the names surveyed (not an exhaustive search of all crate names).

- `tui-markdown` explicitly calls itself an experimental PoC. S5b compared rendered fixtures at widths 100 and 40: boxed tables differ from S5's lighter rules; narrow tables can grow tall; links show URLs rather than OSC 8; quote continuations and nested fences have styling gaps. Merman flowchart renders at width 100 but falls back to source at width 40; sequence renders at both. Use `OverflowPolicy::Error` and source fallback.
- Collapsed read/search/execute/edit/fetch/MCP/delegate rows each occupy one physical line. Mouse and Enter toggle expansion; reflow/scroll hit maps track the rendered ratatui buffer. The proposed per-item cache key is `(id, revision, width, view, theme)`; rows are prewrapped (one `Line` per screen row), and hit-testing excludes separators. Contract details are in DESIGN §12 and the result.
- Streaming re-renders the **full document** per update and reports only a conservative stable prefix before a top-level blank line; candidates containing `[` are held because later reference links can change earlier spans. There is no tail-only cache. Round-2 fixes serialize parser-resolved reference definitions without container markers (global first-definition precedence retained) and shrink continuation indentation to fit wide graphemes. Tested 1/9-byte streams retained frozen rows and matched one-shot text/styles; cross-fence footnote numbering remains limited. This is not a universal equality claim.
- **Fresh measurements:** Linux x86_64, rustc 1.96.1, 4 logical CPUs; one empty-target release build per backend, warm registry/toolchain cache, default parallelism, no sccache; wall time includes linker; `strip=true`; full demo binary. Package counts deduplicate host `cargo tree`, exclude root, and include proc-macro paths.

  | Engine + merman | Clean release | Stripped demo | Host packages (normal / incl. build) | First TypeScript grammar |
  |---|---:|---:|---:|---:|
  | onig | 104.951 s | 10,015,136 B | 163 / 171 | 23.49 ms |
  | fancy | 107.865 s | 11,471,168 B | 166 / 170 | 286.81 ms |

  First-use timing is one process with a shared syntax-set load followed by grammar compilation, not an independent cold-process sample or first-paint guarantee. Other first grammars: Rust 7.70/31.75 ms, Python 4.31/42.88 ms, shell 3.11/44.17 ms (onig/fancy). Onig needs a C compiler; fancy is pure Rust but two-face excludes some grammars (including PowerShell, Sass, ARM Assembly and Babel JavaScript). Both passed tested examples. Onig is the spike recommendation, not owner-approved.
- LOC: 949 nonblank/non-`//` library lines (1,043 physical), 575 nonblank demo/fixture lines (595 physical), and 451 nonblank test lines (484 physical), per `scripts/loc.py` and `evidence/loc.json` (standalone example/scripts excluded, as before). The recovered 533 dense library lines use a different formatting/counting method and are not directly comparable. M1 estimate is 1.2–1.8k owned non-test lines plus tests. Round-2 validation exited 0: 18/18 tests (17 integration + 1 unit) in each of four engine/merman configurations, fixture widths 0..100, Indic list/quote graphemes at 1..5, strict Clippy, default snapshots and both Linux release PTY mouse/Enter/resize/exit smokes. Before-fix regressions exited 101. Final report-only review is pending; no Mac, kitty or zmx visual validation. Historical S5's rustc 1.99 measurements are not a controlled comparison.

**S6: `demi-editor` on helix-core** ([RESULT](../spikes/s6-editor/RESULT.md)). `cargo test`: 58 pass (17 ported owner cases, 33 README behaviors, 8 Helix extras), with five conflicting Pi-spec cases ignored. This is not proof the implementation follows every real Helix behavior: the result preserves some Pi-mode quirks (notably Normal-mode motions move rather than select). Owner chose Helix as authority; M1 must record/rewrite the divergent expectations. The full case table and implementation boundaries remain in the original result.
