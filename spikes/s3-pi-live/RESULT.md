# S3: Pi live RPC, extension UI, zmx attach (Pi 1.2.0, zmx 0.8.1, Linux 6.19, 2026-10-23)

Live model: `--model openai-codex/gpt-6-luna --thinking minimal`. All work in `/tmp/demi-spikes/s3/` (disposable jj repo `repo/`, raw logs `q*/`, isolated zmx via `ZMX_DIR=/tmp/demi-spikes/s3/zmx`). Scripts here use `pirpc.py` (LF-only reader, timestamped `{t,dir,rec}` log). Fixtures were scrubbed (`scrub_fixture.py`) and now live in `fixtures/pi/` (moved for M1 ticket 05); the owner's final check is still outstanding.

## 1. Fresh session path — `q1_session_path.py`
- `pi --mode rpc --session /x/new/agent.jsonl` uses **exactly that path**; `get_state.sessionFile` echoes it at once, even if the file and parent dir don't exist.
- **The file is written lazily**: nothing on disk after `get_state`, nor after closing without a prompt. It appears (header, `model_change`, `thinking_level_change`, the system message and the user message) when the first prompt's user `message_end` arrives, with the parent dir created. After that, entries are appended as each one completes.
- Before the first prompt, `sessionId` is random on each launch (case A). Reopening the same path after a turn keeps the header id.
- Alternative: `--session-dir D --session-id <ULID>` gives a Demi-chosen id. The file name is `D/<ISO-ts>_<id>.jsonl`, though, so the path isn't predictable before `get_state`. `--session-id` can't be combined with `--session`.
- **Implication (gap 2 closed):** Demi picks `SessionRef = <dir>/<agent-id>.jsonl` before spawn and passes `--session <path>`; no read-back is needed. Because no file exists until the first prompt, park, hydrate and attach must accept a missing file (meaning an empty transcript). Also pass `--session-dir <same dir>` so that `/new` and `/clone` while attached land somewhere Demi can see (Q5).

## 2. RPC semantics — `q2_rpc_semantics.py`, fixture `pi-rpc-queue-abort.jsonl`
- **`prompt` while busy without `streamingBehavior`** fails with `success:false`, `"Agent is already processing. Specify streamingBehavior ('steer' or 'followUp')…"`. With `"followUp"` it is queued as a follow-up. **Any other non-empty value (even `"now"`) counts as steer.** When idle, `streamingBehavior` is ignored and the disposition is `started`.
- **`steer`/`follow_up` while idle** return `{disposition:"queued"}` and do **not** start a run (`pendingMessageCount` 1, then 2). They wait until the next `prompt`, which delivers them in order: prompt, then steer, then follow-up, each getting its own assistant reply in the same run.
- **While busy:** steers are delivered after the current tool batch, one per turn (`steeringMode: one-at-a-time`). Follow-ups are delivered after the steers are drained, one per turn. Every queue change emits `queue_update{steering[],followUp[]}`, which carries the full queue text.
- **`get_session_stats` mid-turn** answers in about 1 ms while a tool is running. `contextUsage` was present (`{tokens:2290, contextWindow:272000, percent:0.84}`), as was the cumulative `tokens`/`cost`. `get_state` mid-turn: `isStreaming:true`, `pendingMessageCount:4`.
- **`clear_queue`** returns `{steering:[…], followUp:[…]}` (texts) and emits an empty `queue_update`.
- **`abort`** cancels the bash tool at once (tool result `"Command aborted"`, `isError`). The assistant message then ends with `stopReason:"error"`, `errorMessage:"This operation was aborted"`, not `"aborted"`. Next come `agent_end`, then `agent_settled{aborted:true}`, and only **then** the abort `response` (about 8 ms when nothing is blocking).
- **Abort without `clear_queue`:** the queued follow-up is **not** run. It stays pending (`pendingMessageCount:1` 8 s later) and would go out with the next prompt. So Demi's `Interrupt` must always send `clear_queue` and keep the returned text as the "restore to editor" payload.
- **`agent_end` vs `agent_settled`:** in every run here they came back to back in the same millisecond. `agent_end{messages,willRetry}` carries the run's messages, system message included (12 KB for a 6-message run). `agent_settled{aborted:bool}` is the status edge; drop or trim `agent_end`.
- **Other:** a session's first run emits a `message_end` with `role:"system"` (the system prompt sections). The codec should hide it.

## 3. Extension UI — `q3_extension_ui.py`, `q3b_input_dialog.py`, fixtures `pi-ext-ui-*.jsonl`
- **Shapes** (default extensions and `--no-extensions -e …/rpiv-ask-user-question` behaved identically):
  - single choice: `{"type":"extension_ui_request","id":"<uuid>","method":"select","title":"[Color] Which color?","options":["1. red — Choose red.","2. blue — Choose blue.","3. Type something."]}`, answered with `{"type":"extension_ui_response","id":…,"value":"2. blue — Choose blue."}`;
  - choosing "Type something." then sends `{"method":"input","title":"[Color] Which color?\n\nType your answer:","placeholder":""}`;
  - multi-select becomes `method:"input"` with numbered options in the title and placeholder `"1,3"`.
  - No request carried a `timeout`. The tool result's `details.answers[]` holds `kind` option/custom/multi.
- **Responses to unknown or already-resolved ids are silently ignored**: no record at all.
- **`abort` with a dialog pending does not cancel it.** The ask tool passes no `signal`, so the tool stays blocked and **the `abort` response never arrives**. In both runs, after 20 s `isStreaming` was still `true`. The only cancel is **`{"type":"extension_ui_response","id":…,"cancelled":true}`**. Sending it unblocked everything at once: the tool returned `"User declined to answer questions"`, then came `agent_settled{aborted:true}`, then the abort response. Pi has no "request closed" event; when a dialog does end by signal or timeout, Pi drops the pending entry silently.
- **stdin closed with a dialog pending:** Pi exits with rc 0 within 0.02–0.18 s. The session file ends with an assistant `toolUse` that has **no tool result** (an orphan tool call); Pi reopens it fine for `get_state`.
- **Headless noise with the owner's default extensions** (startup plus turns, RPC):
  - `setStatus{statusKey:"mcp"}` with no text, at startup and again after tool calls;
  - `setStatus{statusKey:"prompt-stash"}` with no text, once;
  - one stderr warning from rpiv-ask-user-question: `"Host-provided extension packages must be declared in peerDependencies… typebox"`;
  - nothing else on stdout. pane-control prints `"pane-control disabled: kitty env detected but kitten @ ls did not respond"` only in the TUI, because it reads `KITTY_*` env inherited from the owner's terminal.
  - No crashes or hangs, and `get_commands` returned 15 (default) vs 7.
- **Implication (gap 10):** release, park and interrupt must first send `cancelled:true` for every open dialog id, then `clear_queue`, then `abort`. The codec should treat a `setStatus` with no `statusText` as "clear". In DESIGN §8 "Open requests are cancelled" now names that mechanism. Resume after stdin close must cope with an orphan tool call.

## 4. Attach handoff with zmx — fixture `pi-after-attach-get-messages.jsonl`
Verified sequence (`q45_rpc.py`, `ptyattach.py`, `demi-session-probe.ts`):
1. RPC seed turn ("codeword PINEAPPLE"); `agent_settled`; close stdin.
2. **Create the session without a terminal:** `zmx attach --labels demi_agent=a1 demi-a1 pi --session F --session-dir D … </dev/null`. The client exits with rc 0 at once and the session keeps running Pi in a PTY. `zmx list` shows `name=demi-a1 pid=… clients=0 … cmd=pi --session … demi_agent=a1`. **Unset `ZMX_SESSION`** first: when it is inherited (Demi itself running inside zmx), `attach` tries to *switch the current client* and fails (`session "cpie" does not exist`).
3. **Drive:** `zmx send demi-a1 "$(printf 'text\r')"`; the turn ran and was written to F. **Inspect:** `zmx history demi-a1 | tail` showed the rendered TUI (answer, footer).
4. **Human attach:** `zmx attach demi-a1` from a terminal redraws the screen (`clients=1`). **`ctrl+\`** (0x1c) detaches: the client exits 0 and the session survives (`clients=0`). The key can be disabled with `ZMX_NO_DETACH_KEY`; `zmx detach` detaches all clients.
5. **Exit detection:** when Pi exits (`/quit`), the zmx session is gone within about 1 s. `zmx wait demi-a1` blocks until then, but exits **rc=1, "1 session(s) disappeared before completing"**: the exit code is lost and `history` is no longer available (only `$ZMX_DIR/logs/demi-a1.log`). Alternatively, poll `zmx list` until the name is absent. `zmx run <name> -d cmd` works differently: it types the command into a login shell, `wait` returns the real exit code (and `list` shows `ended=… exit_code=…`), but the shell outlives Pi and needs `zmx kill`. Not recommended.
6. **Relaunch RPC on F:** `get_messages` returned seed + attached turn (5 messages), and a new headless prompt recalled both. Continuity is verified.
- **macOS:** zmx v0.8.1 ships `macos-aarch64` and `macos-x86_64` tarballs, plus `brew install neurosnap/tap/zmx` (GitHub release and README). Not run on a Mac.
- **Implication (gap 4):** the contract is `attach <name> <cmd…>` (no `--`), with exit = session disappearance. To keep the exit code, wrap the command (`sh -c 'pi …; echo $? > attach.<n>.exit'`). Use `--labels demi_agent=<id>` for reconcile, and a Demi-owned `ZMX_DIR` (short path, and keeps Demi sessions apart from the user's). The daemon can create the session and the TUI only attaches. Kitty graphics were not tested.

## 5. Session change while attached
- `/clone` writes a new file **immediately**: `D/<ts>_<uuid>.jsonl` with header `parentSession: F`. The TUI shows only "Cloned to new session" and never prints the path.
- `/new` switches to `D/<ts>_<uuid>.jsonl` with no `parentSession`, and the file only appears after the first message (lazy write, as in Q1).
- Both land in `--session-dir D`, never next to F unless F is inside D. Without `--session-dir` they would go to `~/.pi/agent/sessions/<cwd>/`.
- The probe extension (`-e demi-session-probe.ts`, env `DEMI_SESSION_TRACE`) logged `session_start{reason:"startup"|"fork"|"new", previousSessionFile, sessionFile}` and `session_shutdown{sessionFile}` for every switch. `/clone` reports `reason:"fork"`. `/resume` and `/fork` were not exercised live; per the types they report `resume`/`fork`.
- **Proposed detection rule:** the attach launch always adds `--session-dir <agentDir>/pi-sessions` and Demi's bridge extension. When the interactive process exits, the new `SessionRef` is the `sessionFile` from the last `session_start` in the trace, or **unchanged if that file doesn't exist** (a `/new` with no message). Fallback when there is no trace (bridge missing): the newest `*.jsonl` in that dir with mtime after attach start, chosen only if it has a non-empty message entry. Otherwise keep F and warn. `/resume` into a session outside the dir is caught only by the bridge. Show a notice ("session changed while attached: new/clone/resume").

## 6. Cache warming — `q6_idle_warm.py`
- The setting is `cacheWarming: "off"|"streaming"|"idle"`, **default `"streaming"`**, and global-only (`~/.pi/agent/settings.json` or `PI_CODING_AGENT_DIR`). In `streaming` mode the warmer stops at `agent_settled` (`cache-warmer.js onAgentSettled`), so **idle warming never happens by default**. The owner's settings don't set it.
- A model is eligible only with `promptCache.{short,long}`. In the bundled catalog **only `anthropic.json` declares it**; openai-codex models, including gpt-6-luna, don't, so they get "cache lifetime unavailable". Even with `idle` mode, idle warming is capped at 30 minutes and needs ≥ $0.05 expected savings (with p=0.15).
- **Per process:** an extension can return `{action:"stop"}` from `cache_warming_decision`. There is no CLI flag, and `PI_CACHE_RETENTION` only selects `long`.
- Measured (default extensions, owner settings, gpt-6-luna): one turn, then 330 s idle → **0 records on stdout while idle, 0 `usage` entries** in the session file; stats unchanged (`cacheRead:0`). Consistent with the code analysis.
- **Implication (gap 19):** drop "cache-warming spend" as a parking reason (DESIGN §4 Park); it applies only to Anthropic models with `cacheWarming:"idle"`. Parking is justified by memory alone. If needed, the bridge can veto warming for parked-soon workers.

## 7. Idle memory — `q37_startup_rss.py` (RSS of the pi process tree after 15 s idle)
| launch | ready (`get_state`) | idle RSS |
|---|---|---|
| default (owner's extensions) | 2.40 s | **164.5 MiB** |
| `--no-extensions` | 1.64 s | **105.8 MiB** |
| `--no-extensions -e rpiv-ask-user-question` | 1.98 s | 113.6 MiB |

Implication: 10 idle default workers come to about 1.6 GiB, which supports auto-park (§4) and `--no-extensions` + allowlist (gap 15) for workers.

## DESIGN changes suggested
- §4 Spawn: precompute the session path; the file is absent until the first prompt. Park: cancel dialogs with `extension_ui_response{cancelled:true}`, then `clear_queue`, then `abort`; change the cache-warming rationale.
- §6 Pi row: "Interrupt = cancel open dialogs + `clear_queue` + `abort`"; the codec hides `role:system` messages, maps `setStatus` with no text to clear, and treats `stopReason:"error"` + `agent_settled.aborted` as interrupted.
- §8: the exact zmx commands above, the `ZMX_SESSION` hazard, the exit watch, and the session-dir plus bridge trace for drift.
- §14: gaps 2, 4 and 10 closed (with the caveats above); gap 3 is answered for Pi; gap 19 is resolved as not applicable by default.

## Remaining unknowns
- `/resume` and `/fork` were not exercised live, and `/tree` moves within one file were not tested.
- No retry, compaction or overflow case was observed separating `agent_end` from `agent_settled`.
- Kitty graphics across zmx reattach; macOS run; zmx behaviour when the human closes the terminal with the client attached.
- Whether an extension dialog that passes `signal` is cancelled by `abort`. The code says yes, resolving to the default with no event to the client.
