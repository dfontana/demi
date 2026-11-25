# Roadmap

What to build next, in order. Behaviour: [DESIGN](DESIGN.md); current state: [STATUS](../STATUS.md); out of scope: [SCOPE](SCOPE.md); owner questions: [OPEN-QUESTIONS](OPEN-QUESTIONS.md). Older milestone plans, ticket briefs and the retired gap/risk lists are in jj history (`jj file show -r 811433f8 docs/ROADMAP.md`, `… docs/DESIGN.md`).

**Built so far** (M0–M2, M3 tickets, images/Mermaid, phone push, cleanup): Pi agents under demid, jj workspaces, CLI and TUI, zmx attach; one global director with native dispatch tools, result/question routing, capacity limits, idle park, notifications; `@` completion, stale-workspace refresh, agent-named workspaces.

**Parent-node boards:** the merged scratch candidate has pull-only coordination for the parent and its immediate children, plus the owner's read-only `space b` view. See [message board](MESSAGE-BOARD.md) for boundaries and acceptance.

## 1. Director loop (owner, 2026-11-18)

Friction from running a director with many workers.

**Built 2026-11-18** (awaiting the owner's try-out): results and questions to a busy parent are held and arrive as one turn when it is idle (DESIGN §5 Push); a worker's result after an owner send carries `prompted_by="owner"` and an excerpt; tree names truncate with aligned status columns at every width; `space d` removes a stopped worker with an explicit workspace choice (DESIGN §12 Removal); a send's `started` receipt reports `thinking` at once (Q46).

Next:
- **Join worker messages.** Worker `send`s (`<agent-message>`) still reach a busy recipient one per model call; joining them needs a durable message queue in demid (DESIGN §5 limit).
- **Tree metrics on phones.** Below about 34 columns of tree, cost and context % give way to the name; the layout still jumps from full width at 91 columns to a 30-column tree at 92. Revisit after the owner's try-out.
- **Shim removal candidate** (isolated, not deployed): daemon-owned headless I/O, no adoption after restart, explicit resume, generation-fenced cleanup. Live Mac and terminal verification and a quiescent cutover are separate owner steps. See [DESIGN §4](DESIGN.md#4-process-model).

## 2. Attach less

- **MCP and Pi windows in Demi.** Many Pi commands (MCP management and others) need an attach today. First find what Pi's RPC mode exposes, then bring the useful ones into the TUI.
- **Steering inside an attached Pi** reaches the dispatcher (see §1).
- **MCP OAuth visibility:** show "needs auth" rather than hiding the server; browser-opening extensions (e.g. plannotator) as a notice.

## 3. Remote hosts

Each machine keeps its own daemon and state; the local TUI and CLI reach a remote demid over SSH; `AgentRow` and the registry gain `host`. Write the design first.

## 4. Claude Code

The Claude adapter (codec, driver, and fixture-based codec tests), the permission and questionnaire inbox, `demi mcp` (rmcp stdio MCP server) for Claude directors, the rate-limit meter, per-account capacity (default 4, `limits.per_account`), mixed-harness dispatch. Facts: [REFERENCE › Claude Code headless](REFERENCE.md#claude-code-headless-v21310); design notes in the appendix.

**First:** record the residual headless facts REFERENCE lists as unverified (elicitation, `request_user_dialog`, multi-select AskUserQuestion, auto-compaction, `rate_limit_event` warning/rejected states, `--fork-session`, `stop_task`, `initialize` hooks, leaf choice on resume, whether `now` hard-aborts unbackgroundable tools, `get_usage` stability). **Pre-authorized** on S4 terms: Haiku, low effort, subscription, disposable `/tmp` repos, scrubbed, owner checks before commit, about $0.10. Rate-limit states only if they occur naturally; never provoke one.

## 5. Review and workspace actions

**Feature-review MVP** (merged scratch candidate; owner acceptance pending): review a durable feature across pinned jj rounds, record decisions, blockers, evidence and approval, and reopen its metadata from the CLI or read-only TUI. Demi prints manual Hunk commands and stores only an advisory window ID. See [feature review](FEATURE-REVIEW.md).

- Deeper Hunk integration remains unstarted: no automatic reload, persisted Hunk recovery, comment import or inline diffs in the MVP.
- kitty `space A`: attach in a new tab (`kitty @ launch --type=tab --cwd <ws> …`, needs `allow_remote_control`), behind a small terminal strategy so other terminals can be added.
- `space t` / `space e`: a shell or `$EDITOR` in the agent's workspace without touching the lease.

## Pick up when nearby work touches it

- TUI leader actions (`w` workspace diff/forget, `c` compact, `m` model) and `gd`/`gp`/`gi`/`gw` chords outside the input.
- Config: a TOML keymap; a theme file with optional Pi theme import; `resume.message`, `workspaces.root`, `workspaces.default_base`, `harness.<id>.{command, extra_args}`.
- Workspaces: a not-a-repo badge on shared agents; a CLI flag for `join`.
- Pi UX: JSONL export, extension `set_editor_text` prefill, jump between prompts; image animation and placement ids.
- Debt: the unexplained attached-restart `ConnectionReset`; no recorded-fixture test for the Pi codec's `thinking_delta` path and edit diffs (recording needs owner authorization).
- Daemon API and registry additions (`agents.list` filter, `AgentDetail`, image sends, event-kind filters, `daemon.shutdown(park)`, RSS in `daemon.status`, request kind, usage history) only when a feature needs them.

### Multi-director mode (proposed; unscheduled)

Retain the single-root tree and default single-director workflow. Only when the owner explicitly adds a project thread, show independently expandable groups with owner-editable labels and restore each group's selection/context without pausing others. Each thread would have its own director context, workers and todos; sends, results and questions/answers must reach the right thread even when not selected. Routing, ownership, persistence and review links remain open design questions. Not part of either the feature-review or board MVP.

## Later

- The ACP adapter once the owner uses an ACP agent. ACP maps `session/prompt`, `session/cancel`, `session/update`, `session/request_permission` and `elicitation/create` almost one-to-one onto Demi's vocabulary; no steer or follow-up; MCP through `session/new.mcpServers`; attach depends on the agent.
- Conflict surfacing; transcript search; budgets; a session-file fallback for expired launch logs (and a persistent transcript index).

## Owner checks

Live checks only the owner can run; not implementation work. Steps: [DOGFOOD](DOGFOOD.md#owner-try-outs), STATUS › Owner next.
- **Images and Mermaid** in kitty (scroll clipping, resize refit, recovery after `space a` and `ctrl+g`, over SSH), text fallbacks in Termius and tmux, Demi inside zmx, the terminal-probe input limit.
- **Stale workspaces**, extension UI and Alt+↑ try-outs.
- **Sleep/wake** with a busy agent and in-flight requests.
- **Bridge delivery while attached:** results and questions reaching an attached parent (fake and mocked tests only so far).
- **[Real-Mac check](DOGFOOD.md#real-mac-check)** when the Mac is available: launchd reparenting, notify-rust's ObjC half, zmx, kitty remote control, `periodic` tmp cleaning of live sockets, Mermaid font discovery.

## Risks

| Risk | Signal | Fallback |
|---|---|---|
| `tui-markdown` falls short | dogfooding vs S5b snapshots | an own pulldown-cmark renderer (~1.9k lines); never two, never vendor |
| `helix-core` git dependency (unversioned API, rare releases) | a tag bump breaks the build | stay pinned; if irrecoverable, reimplement the needed motions (~1k lines) rather than vendor |
| Harness protocol drift | fixture tests fail on a bump | `#[serde(other)]`/untagged fallbacks; `raw` events |
| Memory per idle harness | RSS (planned) | parking; lower `max_running`; `--no-extensions` list for Pi workers |
| A systemd unit stop kills agents (S2c) | agents go `interrupted` with the terminal | accepted (owner) |
| Claude headless differs from its docs | fixture recording | degrade capabilities (no questionnaires → plain permission) |
| Handoff feels clunky | dogfooding | a PTY preview (tui-term + vt100), or keep the agent attached until it exits |
| jj churn with many writers | dogfooding | shared mode for read-only work; the owner (or the director on request) integrates |
| Shared Claude rate limits | `rate_limit_event` | stop as rate-limited (owner); per-account capacity; manual handoff |
| Harness wire-script and zmx fixture fidelity | dogfood differs | adjust explicit fixture records from observed behavior; new live captures only with owner authorization |
| macOS untested, no CI | the real-Mac check fails | fix on the Mac |

## Appendix: Claude Code design notes (planned, not built)

- **Launch:** `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --replay-user-messages --permission-prompt-tool stdio --session-id <uuid>` (later `--resume <uuid>`), `--mcp-config <agentDir>/mcp.json --strict-mcp-config`, explicit `--permission-mode auto` (owner; no permission field in `SpawnSpec`). First strip every inherited `CLAUDE*` variable (else transcript saving stops), then set `CLAUDE_CODE_EMIT_SESSION_STATE_EVENTS=1`. Never `--bare` (ignores subscription OAuth). Don't send `initialize.supportedDialogKinds` until rendered. The generated `mcp.json` holds the selected servers plus `demi`, with Demi's identity env set explicitly in the `demi` server's `env`; for a Claude director `inherit` means its `mcp_status` set. Plugins, user hooks and CLAUDE.md still load (owner).
- **Spawn handshake:** `initialize`, with capabilities from the first `system/init` (feature-detect there). A `Capabilities` struct (steer, follow-up, interrupt, compact kind, stats, interaction kinds, MCP scoping kind, set_model, thinking, commands, attach) drives the UI; features degrade, never break.
- **Send:** user message with Demi's `uuid` and `priority:"next"` (steer) or `"later"` (follow-up), never `"now"`; `cancel_async_message` withdraws one. Receipts: `command_lifecycle` keyed by the uuid. `Interrupt{cancel_queued}`: one `ctrl+c` keeps the queue (runs next), a second cancels it.
- **Codec:** `stream_event` deltas → chunks; `assistant`/`user` → finalized items; `tool_use`/`tool_result` nested by `parent_tool_use_id`; `result` → usage and turn boundary; `can_use_tool` → interaction, `control_cancel_request` → `Cancelled`; ignore Demi's echoed `control_response`s; own serde types after the TS SDK's `SDKMessage`, with `#[serde(other)]` and a raw fallback. Synthesize a diff for Edit (from `old_string`/`new_string` or `structuredPatch`), make paths cwd-relative, strip Read's `cat -n` gutter. Tool kinds: `Read`/`LS` read, `Grep`/`Glob` search, `Edit`/`MultiEdit`/`Write` edit, `Bash`/`BashOutput`/`KillShell` execute, `WebFetch`/`WebSearch` fetch, `Task`/`Agent` delegate, `TodoWrite` todo, `mcp__server__tool` mcp, `AskUserQuestion` question.
- **Status and autonomous turns:** `session_state_changed` drives status, not Demi's sends. Background-task completions start turns Demi didn't send (`system/task_notification`, `origin: Harness`); status, delivery and the inbox can't assume a Demi send per turn. Test with `stream-now-backgrounds-bash`.
- **Stats:** `result.usage` per turn; `get_context_usage` at turn ends and on demand, never on a timer; `rate_limit_event`; `get_usage` read tolerantly.
- **Compact:** `/compact` prompt; `compact_boundary`. **Hydrate:** the transcript JSONL leaf walk.
- **Inbox kinds:** permission (allow / allow always / deny, message, updated input); `AskUserQuestion` questionnaire (multi-question, multi-select, previews; answers in `updatedInput`); `elicitation` forms (accept/decline + content); multiselect as checkboxes, questionnaires as tabs with previews, forms generated from JSON schema. Any `can_use_tool` that auto mode still raises routes like other requests.
- **Rate limits:** `rate_limit_event` with status `rejected` stops the agent as rate-limited (shape to verify).
- **Attach:** `claude --resume <id>` from the recorded cwd (session ids are per project dir). A second writer forks the session, so attach and resume check `claude agents --json` first and refuse with a notice. `attach.begin` waits only for the current turn; if background tasks still run, offer attach anyway, keep waiting, or interrupt. Decide then whether to detect a `/resume` or fork while attached. Agents without a TUI hide `space a`/`A`.
- **Trust proposal:** before an attach, read `~/.claude.json`; if neither the cwd nor an ancestor is trusted, ask once ("Trust <workspaces root> for Claude?") and on yes write that root's `hasTrustDialogAccepted: true` (re-read, atomic replace, re-check, since running Claude rewrites the file); on no, attach and let Claude ask. Shared-mode agents use their repo's trust. No setup command (owner).
