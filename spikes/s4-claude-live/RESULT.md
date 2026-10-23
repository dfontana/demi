# S4: Claude Code headless, live (claude 2.1.310, Linux 6.19)

Live probe of `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --permission-prompt-tool stdio --session-id <uuid> --replay-user-messages`, env `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`, `--model haiku --effort low` (resolves to `claude-haiku-5-5`), subscription OAuth, owner's normal `~/.claude` config, disposable git repos under `/tmp/demi-s4-*`. Driver: `drive.py <scenario>`; viewers `show.py`, `results.py`; `scrub.py` makes fixtures. Raw logs: `/tmp/demi-spikes/s4/` (not committed). Fixtures in `fixtures/` are scrubbed and **pending owner review**. Total spend was about $0.08 at haiku list price, on the subscription.

Driver gotcha: a process started from inside Claude Code inherits `CLAUDECODE`, `CLAUDE_CODE_CHILD_SESSION`, `CLAUDE_CODE_ENTRYPOINT`, `CLAUDE_JOB_DIR`, `CLAUDE_CODE_MESSAGING_*` and others. The interactive TUI then reported "Transcript saving is off — inherited CLAUDE_CODE_CHILD_SESSION marker". **demid must strip every `CLAUDE*` variable before spawning** (drive.py does this from item 8 onwards).

## 1. initialize and `system/init`
- Request: `{"type":"control_request","request_id":"req_…","request":{"subtype":"initialize","hooks":null,"supportedDialogKinds":["probe_unknown_kind"]}}`. The CLI accepted the unknown dialog kind silently. The response (about 0.8–3 s, after the SessionStart hooks) contains `commands[{name,description,argumentHint,builtin?}]`, `agents[{name,description,model?}]`, `output_style`, `available_output_styles`, `models[{value,resolvedModel,displayName,supportsEffort,supportedEffortLevels,…}]`, `account{email,organization,subscriptionType,apiProvider}`, `pid`, `claude_code_version`, `current_permission_mode`, `session_state:"idle"`, `fast_mode_*`, `remote_control_*`, and `capabilities:["ui_surface_v1","mcp_call_result_not_for_model_v1"]`.
- `system/init` arrives only after the first user message, and again at **every** turn start, including queued turns. Keys: `cwd, session_id, tools, mcp_servers[{name,status,source}], model, permissionMode, slash_commands, terminal_slash_commands, apiKeySource:"none", claude_code_version, output_style, agents, skills, plugins[{name,path,source,version}], capabilities, memory_paths, original_cwd, additional_directories, messaging_socket_path, fast_mode_state, per_turn_effort_active, view_mode, user_message_uuids`.
- `system/init.capabilities` is a longer list than the one initialize returns: `interrupt_receipt_v1, interrupt_cancel_queued_v1, interrupt_send_now_v1, interrupt_requeue_taken_v1, msg_lifecycle_v1, request_marker_lists_v1, lifecycle_wakeup_source_v1, sdk_mcp_tools_list_changed, sdk_mcp_manifests, mcp_read_resource_v1, mcp_tool_ui_meta_v1, ui_surface_v1, mcp_call_result_not_for_model_v1`. **Feature-detect from `system/init`, not from initialize.**
- MCP `status` can be `connected`, `pending` or `needs-auth` at init time: connection doesn't block init. The owner's user SessionStart hooks run headless (`system/hook_started`/`hook_response` arrive before the initialize response).
- `supportedDialogKinds`: the binary's Zod `describe()` says that when the field is absent the CLI "fails closed" (no dialog). The only kind named there is `refusal_fallback_prompt`. Other `kind:"…"` literals (`permission_prompt`, `device_mcp_consent`, `fable_overage_consent_prompt`, `unattended_serving_consent`, …) are candidates only [B]. No `request_user_dialog` was observed.
- Implication (DESIGN §6 handshake): do not send `supportedDialogKinds` until Demi can render one. `SessionInfo` comes from the initialize response, and capabilities come from the first `system/init`.

## 2. Steering (`fixtures/stream-steer-next-later-now-cancel.jsonl`, `stream-now-backgrounds-bash.jsonl`)
- Every stdin user message produces `command_lifecycle{command_uuid, state}` with states `queued → started → completed | cancelled`. This is the receipt Demi needs, keyed by our `uuid` (`msg_lifecycle_v1`). With `--replay-user-messages` the user record is echoed with `isReplay:true` when it is dequeued, not when it is received.
- `next` sent during a 3×`sleep 2` turn was injected after the current tool result. It had its own `started`, but the turn ended in **one** `result` whose `user_message_uuids:[orig, next]` and `queued_turn_count:1`. The text was "Done.\n\nBANANA".
- `later` ran as its own turn after that `result`. `system/init` fired again and the `result` had `user_message_uuids:[later]`. No `idle` arrived between the queued turns: the state stayed `running` until the queue drained.
- `cancel_async_message{message_uuid}` on a queued `later` → `{"cancelled":true}` plus `command_lifecycle state:"cancelled"`, and it never ran.
- `now` during a running Bash: the Bash call was **moved to the background**, not killed. Its tool_result read "Command was moved to the background (ID: …) so that a message that arrived while it was running can reach you; it was not interrupted". The turn then ended with `result{subtype:"success", stop_reason:"tool_use", terminal_reason:"aborted_tools"}`, the original command was marked `cancelled`, and the `now` message ran as the next turn. When the background task finished, `system/task_notification` started **an autonomous turn whose `result.user_message_uuids` is null**. No `system/turn_preempted` was ever emitted.
- Implication (DESIGN §6 and §7): Demi must accept turns it didn't start (background Bash and Agent completions), so `RunStatus` has to follow `session_state_changed`, not Demi's own sends. `now` is "background then preempt", not an abort.

## 3. Interrupt (`fixtures/stream-interrupt-cancel-queued.jsonl`)
- `interrupt` while `sleep 8` ran and a `later` was queued → `{"still_queued":["<uuid>"]}` (no `cancelled` key). The running Bash got a synthetic `tool_result is_error:true` "The user doesn't want to proceed with this tool use… STOP…", followed by a user text record "[Request interrupted by user for tool use]". Then came `result{subtype:"error_during_execution", is_error:true, terminal_reason:"aborted_tools", result:null}`, and the queued message **ran next**.
- `interrupt{cancel_queued:true}` → `{"still_queued":[],"cancelled":["<uuid>"]}`. The queued message got `command_lifecycle cancelled` *before* the response, then the aborted result arrived, then `idle`.
- A side effect: on its next turn the model treated the interrupted call as a user rejection and refused to rerun it. Demi should send explicit wording after an interrupt.

## 4. Permissions (`fixtures/stream-permissions.jsonl`, `transcript-permissions.jsonl`)
- With `--permission-mode default` (needed: the owner's settings default to `auto`), read-only Bash (`sleep; echo`) and Read are auto-allowed with no `can_use_tool` (`tool_result_meta.permission_decision.source:"config"`). Writes and Edit prompt.
- Observed `can_use_tool` fields: `tool_name, display_name, input, description, permission_suggestions[{type:addRules|addDirectories|setMode, rules?, directories?, mode?, behavior?, destination: localSettings|session}], blocked_path?, tool_use_id, requires_user_interaction?`. `title`, `decision_reason` and `agent_id` did not appear.
- `allow` with a rewritten `updatedInput` ran the rewritten command (`REWRITTEN`). `deny{message}` produced a tool_result with `is_error` and content = message, and `result.permission_denials[{tool_name,tool_use_id,tool_input}]`. The CLI **echoes our control_response on stdout** (with replay on), so the codec must ignore control_responses whose `request_id` is not one of ours.
- `requires_action` fired before every `can_use_tool` (6/6 including AskUserQuestion), and `running` followed the answer or cancel. **Verified reliable** for can_use_tool.
- `priority:"now"` while `can_use_tool` was pending → **`{"type":"control_cancel_request","request_id":"<can_use_tool id>"}`**. The tool_result was "Tool permission request aborted" (`permission_decision.source:"user_abort"`), the result was `aborted_tools`, and then the `now` turn ran.
- `interrupt` while pending → the same `control_cancel_request`, then the interrupt receipt and an `error_during_execution` result. A late `allow` sent afterwards was silently ignored (the file was never written).
- Implication (DESIGN §7): `control_cancel_request` → `InteractionClose{Cancelled}`; `requires_action` → `WaitingInput`. A late answer is harmless but must show as "expired" in the inbox.

## 5. AskUserQuestion (`fixtures/stream-askuserquestion-ctxusage.jsonl`)
- Out: `can_use_tool{tool_name:"AskUserQuestion", input:{questions:[{question,header,options:[{label,description}],multiSelect}]}, tool_use_id, requires_user_interaction:true}`.
- In: `{"behavior":"allow","updatedInput":{"questions":[…same…],"answers":{"Which fruit do you prefer?":"Pear"}}}`. The tool_result reads `Your questions have been answered: "Which fruit do you prefer?"="Pear". …`, and `tool_use_result` holds `{questions, answers}`. Multi-select was not exercised.

## 6. Usage and stats
- `get_context_usage{detail:"summary"}` works while idle before any turn (`apiUsage:null`) and mid-turn (40 ms). Keys: `categories[{id,name,tokens,kind}], totalTokens, maxTokens, rawMaxTokens, percentage, model, autoCompactThreshold, isAutoCompactEnabled, autocompactSource, messageBreakdown, apiUsage{input,output,cache_*}, memoryFiles, mcpTools, skills, slashCommands`. "summary" **still includes the large `gridRows`**, about 20 KB.
- `get_usage` (300–500 ms, makes a network call): `{session{total_cost_usd,…,model_usage}, subscription_type, rate_limits{five_hour{utilization,resets_at,…}, seven_day, ~25 codename keys (null)}, limits[{kind,group,percent,severity,resets_at,is_active}], spend, extra_usage, seven_day_breakdown, behaviors}`. The codename keys suggest it is **unstable**. Read only `limits[]` and `rate_limits.five_hour|seven_day`, and only tolerantly.
- `rate_limit_event` arrives after each API response: `{rate_limit_info{status:"allowed", resetsAt, rateLimitType:"five_hour", overageStatus, isUsingOverage, unifiedWindows{five_hour{utilization,resetsAt,status}, seven_day{…}}}}`.
- `get_session_cost` returns preformatted text only.
- `result` includes `usage`, `modelUsage{…contextWindow,maxOutputTokens}`, `model_usage_since_last_result`, `terminal_reason`, `ttft_ms`, `result_index` and `subagent_stats`. A `/compact` result has `num_turns:0, stop_reason:null`.

## 7. MCP scoping (`fixtures/stream-mcp-plain-plugin.jsonl` vs `stream-mcp-strict-plugin.jsonl`)
The tests added a project `.mcp.json` (`s4projecho`) and `--plugin-dir` with a plugin `.mcp.json` (`s4plugecho`).
| launch | `init.mcp_servers` (name/source) |
|---|---|
| plain | `s4projecho/project` (connected, **no trust prompt**), 4× `claude.ai …/claudeai` |
| + plugin | `plugin:s4-echo-plugin:s4plugecho/plugin`, `s4projecho/project`, 4× claudeai |
| `--strict-mcp-config --mcp-config f` (± plugin) | **only** `s4echo/dynamic`; tools only `mcp__s4echo__echo` |
| `--setting-sources user,project` | same as plain |
| `--setting-sources project` | user plugins gone; claude.ai connectors **still present**; project server `pending` |
- **Verified: strict drops project, claude.ai connectors and plugin-provided MCP servers.** Plugins themselves still load (LSP plugins, plugin skills), and so do the owner's user hooks (e.g. a `PreToolUse` Bash no-git hook) and CLAUDE.md. `--setting-sources` never removes claude.ai connectors.
- Implication (DESIGN §10): the Claude row is confirmed and `ENABLE_CLAUDEAI_MCP_SERVERS` isn't needed under strict. Profiles need a separate decision on user hooks and plugins (`--setting-sources project,local` drops user plugins and hooks but also the owner's permissions/model settings).

## 8. Session handoff
- Headless session → `claude --resume <id>` (interactive, in zmx, same cwd) showed the full history and continued it, under the same session id.
- **The first interactive run in a cwd that was only ever used headless shows the workspace trust dialog**: `-p` never asks and never records trust. Accepting it wrote a trust entry for `/tmp/demi-s4-handoff` to `~/.claude.json`; this is the only change to owner state. A `claude --bg` in an untrusted cwd is refused with "Workspace not trusted".
- After exiting the TUI, a headless `--resume <id>` continued on the TUI's branch, so continuity held.
- Implication (DESIGN §8 attach): expect a trust prompt on first attach, or pre-flight it. Demi must not write `~/.claude.json` itself without an owner decision.

## 9. Two writers, agent view, `--bg`
- TUI open plus a headless `--resume` on the same id: **no lock and no error**. Both append to one JSONL, and each continues its own `parentUuid` chain, so the tree **forks** inside the file. Neither saw the other's turn (the TUI answered "PAPAYA, KUMQUAT" without LIME). Two concurrent headless `--resume` processes behaved the same way. On the next resume, the most recently written leaf won and the other branch was orphaned. (`fixtures/transcript-handoff-two-writers.jsonl`)
- Reusing `--session-id <existing>` in the same cwd fails: "Error: Session ID … is already in use." In a different cwd it creates a new, unrelated file. Ids are namespaced per project dir.
- `claude agents --json`: a live `-p` child shows as `{pid,cwd,kind:"interactive",startedAt,sessionId,name,status}` (no `id`/`state`); two writers show as two entries with the same sessionId. Background sessions add `id,state` (`working|blocked|done`); a bg session waiting on permission is `status:"idle", state:"blocked"`.
- `-p --resume <running bg id>` is **refused** on stderr, and the process exits before answering initialize: "That session is running in the background (…). Run `claude attach …` … or `claude stop …` first … Add --fork-session to branch off a copy instead."
- `--bg --resume <id held by a live -p>` is **not refused**. It silently forks to a **new session id** carrying a copy of the history. No `.claude/worktrees` isolation was observed for these bg runs. Cleaned up with `claude stop` and `claude rm`.
- Implication: Demi's lease is the only lock (the DESIGN §6 "Session lock" row holds, but "interleave" is really "fork"). Detect foreign writers with `claude agents --json` by sessionId before resuming.

## 10. Transcript JSONL for hydration (`fixtures/transcript-*.jsonl`)
Path: `~/.claude/projects/<cwd with / → ->/<sid>.jsonl`. Subagents live at `<sid>/subagents/agent-<agentId>.jsonl` plus `.meta.json` (`agentType, toolUseId, spawnDepth, finished`).
- **Hydrate from:** `user` (string content = prompt; `tool_result` blocks with `toolUseResult` structured output; flags `isMeta`, `isCompactSummary`, `isVisibleInTranscriptOnly`, `turnOrigin: human|task_notification`, `promptSource: sdk|system`, `origin`), `assistant` (**one content block per record**, merge by `message.id`; `thinking` blocks are empty plus a signature on haiku), and `system` (`compact_boundary` with `parentUuid:null`, `logicalParentUuid`, `compactMetadata{trigger,preTokens,preservedSegment{headUuid,anchorUuid,tailUuid}}`, and `turn_duration`).
- **Skip but tolerate:** `attachment` (about 60% of records, and **they carry uuids in the `parentUuid` chain**, so index every record with a uuid), `queue-operation`, `last-prompt{leafUuid}`, `api-request`, `api-request-blob` (full system prompt and CLAUDE.md text: never render or ship it), `api-request-shape`, `atis-latch`, `cost-state`, `file-history-snapshot`, `mode`, `permission-mode`, `ai-title`, `agent-name`.
- **Algorithm:** index records by uuid → choose a leaf (the last written user or assistant record; `last-prompt.leafUuid` is a candidate signal, not verified) → walk `parentUuid`, jumping across a compact boundary through `logicalParentUuid` if pre-compact history is wanted → keep the user and assistant records. Sidechain (subagent) records are `isSidechain:true, agentId` in the separate file. Link them to the `Agent` tool_use through `toolUseResult.agentId`. `/compact` appears as user records `<command-name>/compact</command-name>` and `<local-command-stdout>`.
- The Agent tool **backgrounds subagents by default** (`isAsync:true`). Completion comes back as a `<task-notification>` user record with `turnOrigin:"task_notification"`, and live as `system/task_started|task_progress|task_updated|task_notification|background_tasks_changed`.

## 11. RSS
One idle headless `claude` process with no child processes (claude.ai MCP is proxied over HTTP): **252 MB** after initialize and **265 MB** idle after one turn (VmRSS). Ten idle workers cost about 2.6 GB, which strengthens DESIGN §4's case for parking idle Claude children.

## Implications summary (REFERENCE "Claude Code headless", DESIGN §6/§7/§10/§14)
- REFERENCE: bump to 2.1.310; mark init timing, strict MCP, `requires_action`, `control_cancel_request`, the interrupt receipt and AskUserQuestion as **verified [L]**; add `command_lifecycle`, the control_response echo, `now` = background-then-preempt (no `turn_preempted`), autonomous turns, the capability lists, and the fork behaviour of two writers and of `--bg --resume`.
- DESIGN §6: the Claude Status row should list `session_state_changed` plus `command_lifecycle`; the Session lock row should read "none; concurrent writers fork the parentUuid tree"; the Hydrate row should get the item-10 algorithm; the codec gets the `CLAUDE*` env scrub and pins `--permission-mode` explicitly.
- §14 gap 17 is mostly closed. New gaps:
  - unsolicited turns from background tasks;
  - the trust prompt on first attach;
  - owner user hooks and plugins leaking into workers;
  - 250 MB per idle child.

## Remaining unknowns
- These were not exercised: `elicitation`, `request_user_dialog`, multi-select AskUserQuestion, auto-compaction, `rate_limit_event` warning/rejected states, `--fork-session`, `stop_task`, and hooks registered via initialize.
- Leaf selection on resume: `last-prompt.leafUuid` vs file order is unconfirmed.
- Whether `now` hard-aborts tools that can't be backgrounded (only Bash was tested).
- `get_usage` field stability.
- Why the bg runs were not worktree-isolated.
- macOS.
