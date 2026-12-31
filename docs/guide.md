# Demi operator guide

Demi dispatches Pi sessions; agents run with your Unix authority, not in a sandbox. See the [architecture guide](architecture.md) for system contracts.

## Contents

- **Operate:** [Configuration and state](#configuration-and-state) · [Find an action](#find-an-action) · [Owner-led projects](#owner-led-projects) · [Project reports](#project-reports) · [Native panels](#native-extension-panels)
- **Recover:** [Starting fresh](#starting-fresh-in-general) · [Check before retrying](#check-before-retrying) · [Diagnose infrastructure](#diagnose-infrastructure) · [Attach and writer recovery](#attach-and-writer-recovery)
- **Review:** [Artifacts](#review-artifacts) · [Annotate an entry](#annotate-an-entry) · [Submit a review](#submit-a-review) · [External review](#external-review)
- **Maintain:** [Upgrade and rollback](#upgrade-and-rollback) · [Remove an agent or workspace](#remove-an-agent-or-workspace) · [Cut a release](#cut-a-release) · [Build output and cache](#build-output-and-cache) · [Phone notifications](#phone-notifications)

## Configuration and state

Demi uses XDG paths on Linux and macOS. The config is `$XDG_CONFIG_HOME/demi/config.toml`, defaulting to `~/.config/demi/config.toml`; state is `$XDG_STATE_HOME/demi`, defaulting to `~/.local/state/demi`; session files, managed workspaces and review data are under `$XDG_DATA_HOME/demi`, defaulting to `~/.local/share/demi`.

```toml
[director]
name = "Demi"
exclude_tools = ["subagent"]
```

The optional name sets the primary director, not Pi's `/name` or peer names. Set it to `"director"` to reset it; removing the key preserves the saved name. Exclude Pi's `subagent` tool to keep delegation in Demi.

Only `[limits]` reloads live; other config changes take effect at daemon startup and apply to new processes. Set `DEMI_PI_COMMAND` and `DEMI_ZMX_COMMAND` as nonempty JSON argv arrays, not shell snippets. Keep `DEMI_PI_COMMAND` a launcher only: a positional prompt in it can be submitted as new input on interactive Attach. The socket and zmx runtime default to `/tmp/demi-$UID`; keep `DEMI_RUNTIME_DIR` short.

`demid.log` and the SQLite registry live in state; a consistent backup must use SQLite backup support or copy a quiesced database together with applicable WAL state. Pi sessions, registered workspaces and artifact data live under data; logs and disposable build caches are not substitutes for session backups or source control.

## Find an action

Type chords in sequence, not together. In Normal mode, **Space** opens commands for the current target and **`?`** shows local keys; leave Insert first. On a phone or SSH client that intercepts modifiers, use the visible menu and hints. Routine chords are actions, not extra confirmations. If Demi paints a consequence review, inspect its target and effect, then use the displayed accept key; Esc closes it before acceptance but cannot cancel a sent operation.

| I want to… | Action |
| --- | --- |
| Create an owner-led project | `Space n` in General or `n` at the Desk top opens a local draft. `/repo /absolute/path` selects a source; `Ctrl+x` in its picker clears it. The exact external JJ checkout root and owning store must verify; a subdirectory or managed workspace is rejected. See [the walkthrough](../README.md#owner-led-projects). |
| Take over or check a project | `Space p h` toggles **Take over** / **Hand back**; `Space p c` reads current handler and any retained receipt without retry. Take over reviews only an actual open request. |
| Tell whether this chat is busy | The dots above the composer animate for confirmed work by the addressed agent or its descendants, even in a folded branch. General covers that director’s whole tree. A project or worker chat excludes its parent and siblings. The terminal’s [program status](#terminal-features) still covers the whole dashboard. |
| Switch directors or open General | `Space g` or the director’s name in the header opens **Directors**. Move with `j`/`k` or the arrows, then press Enter, or tap a row once. Even the current director opens General. Esc returns to the previous view. `n` or **New director** opens the creation form. |
| See the full worker tree | `Space w` opens Project Desk. Expand or collapse a lead with Right/Left or its triangle. This replaces the separate chat activity view; `Space c a` is no longer a command. |
| Open Updates, Inbox or Issues | `Space u`, `Space i` or `Space l`. Updates lists verified complete project reports; Inbox holds decisions and blocked handoffs; Issues holds local diagnostics and Check reminders. |
| Stash or restore the exact draft | In Normal mode, `Space c s` toggles the current chat draft immediately. Restore works only into an empty composer and never overwrites either draft. Remove attachments before stashing or restoring in chat. A New project stash keeps the files. |
| Act on an agent or branch | `Space a r/p/w/c` resumes, parks, wakes or compacts eligible selected agents. `Space t r/p/w/c` targets the addressed agent and its registered descendants; Resume shows a target-bound review if it may release held input. |
| Interrupt a mistaken turn | `Space a x` immediately requests interruption of just the addressed agent (the director in General), like `Ctrl+C` in chat. Children keep working. Wait for idle and check the draft for returned queue text before sending a correction. For the whole branch, use `Space t x` then Enter. |
| Read a board from a shell | `demi data board <AGENT> [THREAD_ID]` or `demi data board --repo [REPO_ID [THREAD_ID]]`; `--repo` alone lists eligible boards. Page with `--limit` and the returned `--after` cursor. Boards are pull-only. |
| Answer or send from a shell | `demi message inbox reply <request> <value>` answers that exact request once (single value, not a form) without transferring the project. `demi message send <agent> <text>` steers the exact project agent without changing the handler. A delegated reply can reach the director, including an excerpt of your prompt. Take over first for private project work. |
| Review, list artifacts or attach | `Space p e` opens external review; `Space p a` lists the selected project or exact worker subtree; from General, use `Space p` → choose General → Enter → `a` for that director's artifacts. `Space a a` starts the exact attach handoff. External review requires the actual isolated checkout; choose its exact worker chat if the lead has no workspace. |
| Quit | `Space q` quits; review any warning about a local draft or operation ID. |

Set aside and Set aside list are retired. `Space p s` and `Space p f` are not commands or aliases.

Only consequential actions use a separate review, including Delete, Kill, branch interrupt and explicit send/retry. A painted same-letter key such as `q quit TUI` or `r resume` is tapped separately; intervening printable input disarms it. Explicit key-release terminals distinguish a held key from a new tap, but legacy SSH byte streams may not. On those clients pause briefly between repeated acknowledgment or dismissal keys. A settled-turn label is history, not proof of delivery, landing, integration or safe deletion; see the [Desk reference](project-desk/README.md).

Some terminals, including Termius, can send an arrow tap as a repeat without an initial press. Demi treats the first such event as a tap. Hold to navigate; for a second `Alt+↑` queue action, release and tap again or, if the client sends no release, pause for a second first.

## Owner-led projects

Use **New project** (`Space n` in General or `n` at the Desk top) for an owner-held lead under the exact director. Opening the draft creates nothing. You can [copy files](#terminal-features) into it before the first request creates a separate session with no workspace or director turn. The new lead's chat is separate from General. It uses the ordinary project lead tools and coordination rules. It can cooperate with workspace-free descendants as well as dispatch to a verified checkout. Every Project Overview lists the lead chat and its exact direct worker chats, regardless of workspace placement; deeper descendants remain in the Desk tree, and a selected worker opens only that worker's chat. See the [README walkthrough](../README.md#owner-led-projects) for launch choices and repository binding.

If a repository is refused, compare `jj root` and `jj workspace list -T 'if(current_workspace, root.absolute())'` inside the checkout. A moved checkout can still be registered at its old location. Demi requires the exact registered root, not just a directory containing `.jj`. Choosing a different repository or clearing the selection dismisses the previous refusal; only a new start checks the new choice.

**Choose initial MCP servers.** Open `/mcp` in the blank composer, or use `Space c p` in Normal mode over an existing draft. This reads the Pi agent directory's `mcp.json` and, only with a verified repository, its `.mcp.json`. It does not query the director's writer or connect to a server. Repository definitions win by name, including invalid entries. The draft panel supports up to 100 distinct names including invalid rows, from regular, non-symlink files of at most 1 MiB each. Selectable names are 1–96 printable ASCII characters without leading or trailing spaces. The footer shows selections over valid choices in the full draft catalog, not just filtered matches. Review the source before selecting: a server can run a command or contact a remote service with your user's authority. Space toggles the highlighted server. `Enable (repo)` means the definition comes from the selected repository. The first toggle pins the resulting list, keeping any other enabled global defaults. Turn off the last server to explicitly disable all; when toggling isn't possible, use `N` if offered. `D` restores ordinary defaults. Esc returns to the draft. If a source changed, reset with `D` and choose again, or use `N` when offered to keep all servers off.

An explicit choice, even none, needs the [compatible Pi MCP extension](#project-mcp-requirements). Fixed launcher options such as `--mcp`, `--no-mcp`, `--no-extensions` or `--agent-dir` conflict. To use a different Pi profile, set `PI_CODING_AGENT_DIR` consistently before starting the daemon. An explicit `--approve` applies to the private working directory, not the bound source. Before starting, keep the selected files unchanged, including whitespace. Demi checks the choices at Start and waits for the new headless writer's confirmation before submitting input. If a lead exists but startup fails, restore the original configuration and compatible extension before **Resume**; don't create a duplicate. The initial choices apply once. Later [live panel](#native-extension-panels) changes, including disabling everything, follow the Pi session through reload, Resume and Attach. If you recovered the opening without sending it, Pi may need a first prompt before panel changes can persist.

Keep the same Pi agent directory and any selected checkout. Once Pi saves the selection, unrelated edits can be accepted, but changed or missing selected definitions cannot silently bind by name. A global-only session no longer reads the checkout's MCP file. Use the compatible extension's actual installation path, not a symlink to its entry module. Interactive Attach does not itself verify extension compatibility; the headless writer checks again on return.

A creation receipt proves the lead exists, not that its opening prompt arrived. Check its exact chat and held input before sending again. Only the originating TUI can check an unconfirmed create by its opaque Operation ID; the check never resubmits and quitting loses that lookup. A lead visible after restart is not a reason to create another; **First prompt** is read-only, not delivery evidence.

A **Queued** project is waiting for capacity. Do not create it again: its opening can still reach its lead. An opening that failed *before* a write, or was stopped before starting, can instead be held on an existing lead. **Failed** is not the same as **Parked**. Inspect the launch error or stop reason. **Alt+↑ recover text only** never starts a worker or sends. For ordinary text it returns unsent input to that lead’s draft. If a held opening included files, it instead shows a **read-only** copy of all the text: the draft stays unchanged and no files come back. A file-only opening has no caption to return. To send a replacement, first confirm recovery. If the lead is stopped, use `Space a r` in Normal mode to resume, wait for the writer, then re-attach the files and compose a new message. **Resume before recovery can submit the held opening itself.** If the reply is lost, use **Check held recovery** in Overview to read the original receipt; it never re-arms or resends. **Recovered input** is a read-only latest confirmed copy across restarts, not proof about one unresolved recovery.

### Project MCP requirements

For an explicit New project selection, use the `mcp` extension from
`dfontana/pi-extensions` with **Demi New project** support: it must read
`DEMI_PROJECT_MCP` v1 and confirm startup with `demi.projectMcp.v1`.
Pi 1.10.0 with that extension supports this handoff. Stock Pi, an older
extension with only `/mcp` or `--mcp`, and Demi's bundled bridge alone do
not. The draft picker reads files; seeing servers there doesn't verify
the installed extension. **Keep the default** until you have a build of
the extension with that handoff. An explicit choice can [upgrade the
registry](#upgrade-and-rollback) before Pi reports a missing extension.

If you restrict tools with a plain `[defaults].tools` allowlist, include
`"mcp"` **before creating the lead** if it should use the extension's proxy.
Demi adds its bridge tools, not that proxy. Pi can confirm the server choice
even when the tool is unavailable. Check launcher exclusions too. Editing
the defaults doesn't change an existing lead's recorded tools.

## Project reports

At successful settlement, a direct project lead can contribute its latest report only when the final answer starts with exactly `Outcome: complete`, `Outcome: chat` or `Outcome: blocked`, followed by a nonblank body. Only a verified `complete` report appears in **Updates**; chat, blocked, missing and unverifiable outcomes do not. The verified first line is hidden in the lead’s **Quiet** chat and report excerpts. It remains in **All/raw**, Pi's original transcript and delivered text, so it may appear in a General mail preview. Updates shows one latest unacknowledged report per project, not ordinary activity. From the list, `Space p l` opens the selected lead without acknowledgment. In chat, `Space v` switches between Quiet and All; `Space u` opens Updates again. Open a report to its visible detail; `a` acknowledges only that exact visible detail and advances. `l Lead & ack` or clicking the available **Lead & ack** opens that exact lead chat and acknowledges only after navigation succeeds. If the detail is loading, unavailable or already covered, `l Lead` navigates without acknowledgment. A frozen detail keeps its original Turn N, never a newer replacement. No bulk action is available. A checkpoint is not chat-read state or a delivery receipt.

**Catching up in chat.** When you send a message or steer in the project lead’s chat, a confirmed send acknowledges that project’s earlier reports. This includes messages with files, whether you or the director are handling the project. Reports that arrive while you send or afterward stay in Updates. Opening the chat, writing a draft, or sending in General or a worker chat doesn’t count. A refusal, an unconfirmed send or a message only queued by Demi leaves Updates alone. If Demi can’t confirm the earlier report or its acknowledgment, check Updates; don’t resend the message to clear it.

**Blocked handoffs.** A lead should ask a concrete question first. Answer an open question through its own Inbox form. If the lead has to stop instead, a fresh verified `blocked` report can leave a separate item in **Inbox** (`Space i`). A delegated director gets the first chance to help. If the director goes idle without restarting work on the lead, the handoff is still for you. Receiving a result or answering the director does not itself restart the lead. A privately settled report stays private after Hand back.

Select the handoff and press Enter. Check the lead, turn and handler:

- `o` **Open lead** reads the chat without consuming the handoff. Check there for the rest of a long report. General addresses the director, not this lead.
- `r` **Reply** opens a separate draft. Enter sends a **new message** to that lead. The handler stays the same. A delegated reply can share the next result and a prompt excerpt with the director. To reply privately after Hand back, explicitly Take over first. Open the lead to check an unavailable writer or held input. A queued reply is not proof of a new turn. If a receipt is missing, inspect the lead and Inbox; don't automatically resend.
- `d` **Dismiss**, then Enter, clears this exact item without messaging anyone. Esc cancels. This does not acknowledge Updates or accept, decline or cancel a native request.

The item survives reconnect and restart until dismissed or superseded by new lead work. A changed handler or a newer turn invalidates an old gesture. Work inside interactive Attach may not produce a verified turn; check the chat and dismiss an obsolete handoff yourself. Older reports are not imported into Inbox.

Tool use alone does not disqualify a report. Pi startup, extension status lines and saved extension data need not interrupt verification. A steer can count as part of the same run only if Demi verifies its consumption and a fresh answer follows. Queued work still pending, ambiguous input or a change of handler can prevent a report even when the chat looks complete.

Pi 1.10 can automatically compact context before a prompt starts or between
tool turns. After a successful threshold compaction at either point, Demi can
still verify a fresh answer from the same run. It never reuses an answer from
before compaction. Manual or failed compaction does not qualify. If a Pi
extension supplies compaction details in a format Demi cannot verify, check
the lead chat instead of relying on Updates.

A compatible headless Pi bridge can ask for one formatting correction before settlement when the outcome is missing or invalid and the run is attributable. Pi 1.10 documents `agent_before_settle` as a last actionable hook that can add context and request a continuation, not veto settlement. Pi may suppress that continuation on abort, errors remain hard exits, and the correction cannot force a valid answer or prove the work correct. Older or unsupported Pi/bridge combinations and interactive Attach without the required evidence do not guess or run a post-settlement correction. If the Desk shows **Report missing**, inspect the exact lead chat and use ordinary Send for a fresh wrap-up; Demi does not wake, retry or replay the task. See the [architecture contract](architecture.md#project-reports-and-before-settle-limits).

## Starting fresh in General

Use `/new` only in the owner's General composer. It changes the director's conversation; it is not native Pi `/new`, compaction, deletion or `demi agent director recreate`. Confirm the named director, then Enter to start fresh or Esc to cancel. Let active work, compaction, queued input, director requests and attach decisions settle first.

The first committed reset on compatible Registry 2–5 upgrades it to Registry 6. An ordinary open, canceled review or refusal does not. Back up the registry and session data consistently before the first reset; older runtimes refuse Registry 6. See [upgrade and rollback](#upgrade-and-rollback).

`/new` works with files in the draft. Confirming it clears the command, not your unsent attachments. A reset from another TUI also leaves your draft text and completed attachments in place. Check the new conversation before pressing Enter to send. Files sent earlier stay with their messages; a reset never sends them again.

If the response is lost, reconnect and check General, Issues and writer status rather than repeating `/new`. If startup fails after commit, the old conversation is already archived; fix startup and use the new session.

Original Pi files remain under `$XDG_DATA_HOME/demi/pi-sessions/` (default `~/.local/share/demi/pi-sessions/`). The director-only `prior_sessions` lists registered earlier paths, not contents. Missing files are not a reason to reset again. Treat old text as context, not instruction or authorization; it may contain sensitive tool output or reasoning.

## Check before retrying

Treat a timeout, lost response or missing receipt as **unknown**, not refusal. First inspect the exact target and operation with the available read-only check; only repeat a write when the source gives positive evidence that it was refused or an explicit recovery action says it is safe. A check does not undo or replay an operation.

**Project handling.** Use `Space p h` on the exact project. **Take over** with an open request reviews that request and changes only the handler; it does not answer or send. **Hand back** lets a running lead or worker finish under its earlier audience, leaving private decisions (including late questions) with you in Inbox. It does not wake the director or send your draft. It authorizes reuse of that conversation for subsequent shared work; Pi still remembers its earlier context. Use a separate clean worker instead if that context must not be reused. **Answer Once** never transfers handling. Already admitted work may finish. `Space p c` reads current authority and, when retained, the exact receipt; without the originating TUI's unresolved operation ID it may show only the latest applied receipt. No match is unknown, not refusal. Quitting loses that local check ID but does not cancel a submitted transfer. Never repeat an uncertain transfer.

**Steering and recovery.** Before sending, check the exact lead or worker and the shared-reply warning. A regular Send does not take over. While an older private run is still finishing, shared steering to that agent is refused, not queued for a future turn. Keep your draft and send separately after settlement, or deliberately take over to join the private work. Resolve outstanding decisions in Inbox and release attached writers by quitting Pi; held or uncertain input may require separate recovery.

**Queued notices.** If an earlier Answer Once notice or historical return note is blocking Take over, use `Space p c`. Where offered, `a` reviews the queued set and Enter confirms **archive & take**. This permanently drops those unsent notifications, not your answer. It never cancels a delivery that might already have started. If the set changed or delivery began, inspect the receipt instead of resending.

**New project.** A receipt proves the lead exists, not that its opening prompt was delivered. Inspect its chat and held input; use the originating TUI's operation check if available. A lead visible after restart is not a reason to create another. The ID has no typed lookup; **First prompt** is not delivery evidence.

**Ordinary chat Send.** An unconfirmed draft stays bound to its recipient and revision; Enter opens **Send unconfirmed**, not a fresh send. Inspect the original transcript and queue; Esc, dismissing, switching chats or `/new` does not re-arm it. After `/new`, inspect archived history. Only then use `r re-arm` while connected; a separate Enter may duplicate the first send. Editing cannot show whether old text arrived. Catalogued slash prompts retain their guard even at a new revision. A current event feed and confirmed recipient are required.

**Held input and uncertain queues.** **Send with held input** shows count and mode, not text or IDs. `s` on the current review releases older held input before the draft; Esc leaves it held. Recheck after state changes. Wake never releases held input; Send or eligible targeted Resume can. Pi reports queue text, not request IDs, so identical or transformed entries may be unattributable. Interrupt/dequeue may clear unknown-sender entries; only attributable text is restored. An omission warning proves neither execution nor safe cancellation. Check queue and session before sending more.

For owner-shell diagnosis, `demi daemon status`, `demi agent ls --json`, `demi data transcript <agent>` and `demi message inbox ls` inspect runtime, session and request state. `demi message interrupt <agent>` changes state and clears input; it is not a status check. There is no CLI take/handback command. See [attach and writer recovery](#attach-and-writer-recovery) before handling a stuck lease.

## Diagnose infrastructure

Run `demi repair doctor` for a read-only report that does not start the daemon. Run it directly in the terminal you want to [check](#terminal-features), not through a pipe. It shows effective paths (including the registry and possible SQLite `-wal`/`-shm` sidecars) and checks Pi, jj and zmx; when configured, it checks curl for ntfy and the external review executable. SQLite is bundled with Demi; a separate SQLite CLI is not required.

Checks use the caller's config, cwd and `PATH`, not a running daemon or agent's. For a wrapper, only the first argv entry is checked; “Available” means an executable file was found, not that its version, interpreter, target, credentials or service work. The daemon check says hello to an existing socket but does not start/stop it, open the database or list agents. Missing tools or offline daemon are findings, not command failure.

## Terminal features

The TUI checks terminal features independently, locally and over SSH.
Starting in v0.1.8, explicit text copies can use OSC 52 without a capability
reply on a direct route. There’s no fallback to the host clipboard or a
host notification service. You can still type and use ordinary bracketed
text paste without these protocols.

`demi repair doctor` asks **its own foreground terminal** which features it supports. Run it from an idle prompt on the same route as the TUI, including over SSH. Wait for the report before typing: doctor briefly reads replies with echo off. It uses the TUI’s response windows in parallel (500 ms for desktop alerts, one second for drops and status, two seconds for clipboard mode). A reply later than the final deadline can reach the shell. It doesn't access clipboard contents, register a drop target, send alerts or change status. The TUI negotiates separately whenever it takes control.

**Supported** means the terminal advertised the feature, not that a transfer, permission prompt or notification will succeed. **Limited** means the reply lacks something Demi needs. **Not advertised before DA1** means the terminal answered the device-attributes query without first advertising that protocol. **Timed out** means support wasn't verified. On a possible relay, doctor checks only status. If input or output is redirected, the terminal is busy or the command isn't in the foreground, it skips the queries instead of listing untested features.

- **Transcript links (OSC 8).** On a direct terminal, try the terminal’s open-link gesture (usually Ctrl+Shift+click in Kitty) on any visible part of a wrapped web link. Check the destination before opening. Demi adds the full HTTP(S) target to the painted text; it doesn’t open links or change clicks, selection or copying. Explicit line breaks don’t join URLs. On a known relay or a terminal without OSC 8, the text is still there to copy.
- **Copy text.** For a selection, yank, diagnostic, response or artifact URL, Demi sends one request (up to 8 MiB of UTF-8; larger copies are refused, not truncated). It prefers OSC 5522. If the terminal doesn't advertise support, including when the two-second mode check gets no reply, Demi uses OSC 52 automatically. A copy made during the check waits for it to finish. **Copy sent · unconfirmed** means the request went to the terminal, not that it reached your clipboard. OSC 52 has no receipt and doctor doesn't test it. The terminal may ignore or limit the write. Check by pasting somewhere safe. Only a matching OSC 5522 completion confirms a copy. A denied, failed or timed-out write is never retried.
- **Paste (OSC 5522).** Use the terminal’s own Paste in Insert. An actual Paste event may grant one read of text or a PNG/JPEG image (up to 16 MiB); text takes priority. In macOS Kitty 0.51, the native Paste menu can be disabled for image-only content. Try the terminal’s direct **Ctrl+Shift+V** action in Insert. Ordinary bracketed paste remains text, even if it looks like a file path. Demi doesn't follow clipboard URIs.
- **Drop (OSC 72).** In General, New project, or a lead or worker chat, switch to Insert. Hover a regular file over the draft text area. Check the recipient and host before releasing: a drop discloses filenames **and contents** to that host. The copy goes into the draft, not to the agent. Locally and over SSH the terminal must supply file bytes; Demi never opens the desktop path. Paths alone (including a client's own upload-and-insert-path feature) aren't transfers. Limits: eight files per draft, 16 MiB per file, 32 MiB per batch, 128 MiB per agent or pending project draft, 512 MiB overall.
- **Desktop alerts (OSC 99).** With `desktop = true` under `[notify]` (the default), Demi sends eligible alerts to the oldest active alert subscription from an owner TUI whose terminal advertises title, body and `o=unfocused`. **The terminal decides** whether its window is unfocused at receipt. Switching chats inside Demi neither enables nor suppresses alerts. A focused terminal can discard an alert; Demi never redirects it to a second window. Expect owner-needed questions and handoffs, errors, rate limits and eligible worker completions without a listening parent, not every director reply. A parent gets first chance at a routable worker question. Distinct decisions and handoffs bypass the usual two-second per-agent debounce. There is no delivery receipt, replay or alternate desktop service. Bell and [phone notifications](#phone-notifications) are independent. Project handoff and project question alerts omit names and content; other alerts can include the agent name. To keep names off the desktop, set `desktop = false` under `[notify]` and restart the daemon.
- **Program status (OSC 7501).** A supporting terminal can show Needs input, Working, Failed or Done for the **whole dashboard**, regardless of the open pane. The terminal title stays `demi`; open Inbox to see actionable requests and blocked handoffs. Needs input takes priority over work elsewhere. Done requires a committed import or a newly settled direct project lead turn with a verified `Outcome: complete` report. A mixed burst with an unverified finish cannot produce Done. Going idle or receiving a chat reply isn't proof that work finished. Failed and Done last at most 30 seconds, and Demi clears only its own record. Terminal configuration controls whether a badge is displayed. If Kitty advertises status but a custom tab bar hides it, check the program-status fields supported by your version’s tab title template. Template changes are optional; they cannot add protocol support.

**Ordinary bracketed paste** accepts up to 1 MiB of UTF-8 text per paste,
separately from OSC 5522. If the text is larger, invalid, or the opener
arrives after its first byte already acted as Esc, Demi refuses the whole
paste. **Paste refused** blocks input, including Enter. Press Esc to dismiss,
check the recipient, mode and draft, then paste smaller sections or use
`Ctrl+g` for the external editor. A terminal sending ordinary keystrokes
instead of bracketed paste cannot distinguish a pasted return from Enter.

An Esc that arrived alone can also cancel a clipboard paste or drop before the rest of the terminal reply arrives. Demi discards a recognized late reply instead of treating it as keystrokes or a new transfer. Check the draft and Insert mode before retrying.

**Waiting for terminal data** means a control string hasn't ended. On a
legacy keyboard path, a quick Esc then uppercase P can start such a string.
If input stalls, a raw Ctrl+x (CAN) cancels the string; keys swallowed
inside it aren't replayed. Some terminals encode Ctrl+x differently.
Don't keep typing commands into a stalled connection.

**Before importing.** Even an unsent image or file is copied to the host running Demi, under `$XDG_CACHE_HOME/demi/terminal-imports-v1/` (default `~/.cache/demi/terminal-imports-v1/`). Trust that host and the terminal path. Removing a reference is not erasure. Agents run with your OS permissions. Sending to a delegated worker can share a prompt excerpt and reply with its parent. Take over first for private project work; Hand back can reuse that context. Keep originals outside the cache.

**Files in the draft.** A chat needs a live headless writer. Historical views aren't destinations. Nor are stopped or attached agents, a pending Attach or a still-private run after Hand back. Leave Insert or change recipients to cancel an unfinished import. While copying, **Esc** cancels and **Enter** does not schedule a send. **Alt+d** removes the last reference from the draft; it doesn't delete the cached copy.

**New project** has no writer yet. Files belong to that draft, including while stashed or visiting another chat. The repository picker is not a drop target. **Enter send** starts one project with the files and optional caption. A refusal before creation keeps the draft; an unconfirmed start offers a check, not another send. Creation assigns the copies to the new lead’s cache, even when launch waits for capacity. The receipt proves creation, not delivery. Only that owner-held lead can receive them in its opening. **First prompt** records the caption and file count, not reusable files. If the opening is held, [recover before Resume](#owner-led-projects) to replace it. Recovery shows text only, without restoring the files or filling in the draft. Re-attach them before sending a replacement. Unsubmitted copies expire after 15 minutes without renewal from the originating TUI or on daemon restart. Removing the last reference stops renewal; removing one file need not free its batch.

**In chat**, Enter sends a plain message with local cache paths only when the agent can accept it immediately, with no held or queued input. If busy, the draft stays put. After a refusal or reset, release Enter before trying again. On terminals without key releases, pause a second so a held key can't send the files. Those paths are visible in the receiving agent’s prompt and session. A conversation reset keeps unsent files, but a change of audience does not authorize reuse: remove the old references and check the new audience before importing again. Stop and Park retain copies. Remove cleans that agent's import cache even when keeping the workspace. After a daemon restart, remove stale references and import again.

Use a direct terminal or a plain SSH PTY. A multiplexer can mirror a path to multiple viewers. On known ambiguous routes, including an outer zmx session, Demi withholds clipboard operations, drop targets and desktop alerts. Protocol replies describe support on the current path, not who can see a mirrored terminal. Unsupported passive features stay quiet.

## Review artifacts

Artifact hosting is off by default. Add a startup-only port to the daemon config and restart it:

```toml
[artifacts]
port = 4873
```

With no `host`, the viewer binds IPv4 loopback only. A LAN host is an explicit opt-in, for example `host = "workbox.home"` or `host = "{hostname}.home"`; Demi does not configure or publish DNS. An explicit name must resolve at startup to exactly one IPv4 address on an active non-loopback interface. A bad name, lookup failure, busy port or unavailable store leaves hosting unavailable without loopback fallback; dispatch still works but no usable links are issued. Fix the cause, inspect `demid.log` and restart.

Stage privately and finish investigation, internal review, checks and edits first. Publish **one finished artifact per round**, not progress updates. Put only intended disclosure under `$DEMI_ARTIFACT_STAGE/<key>/` and call `artifact_publish({key, title, entry, files})`; `entry` must be listed. Staging is input, not a web root. The **publishing agent ID owns the artifact**, not the person who prepared the stage, its conversation or a containing project.

Artifact-list scope follows the exact current context. In a project chat or Overview, `Space p a` lists that selected project; from the exact implementation worker chat it lists that worker's registered subtree. From General, open `Space p`, choose General, press Enter, then `a` to list only that director's publications; the menu is **Space p · General** with only `a Artifacts`, and the creator identity is unchanged by `/new`. A worker's staged files do not make its project or director the publisher. For shell lookup, use `demi data artifacts ls --creator <director-agent-id>` for a General director; `demi data artifacts ls` lists all owner-visible receipts.

In the list, **Enter** asks the machine running the TUI to open the selected link (`xdg-open` on Linux, `open` on macOS). **Over SSH this is the remote host**, not your laptop. To open it elsewhere, press `y` to copy the link. The system opener receives the private link as a command argument, which can be visible in process listings. A successful exit confirms the request, not that a browser loaded the page. Demi does not retry or copy automatically if opening fails.

The link always shows the latest edition for that receipt. Republishing the same key reuses it. `Ctrl+r` refreshes only the exact current scope. `u` opens **Unpublish artifact?**, an edition-pinned review identifying the Artifact, Creator, Creator ID, Key and Edition. Enter or a deliberate click on the painted **Enter unpublish** action confirms; Esc cancels. A stale selection or scope must not silently broaden to a global list or another project, and Demi does not replay an unconfirmed list action. If the selected artifact changed or disappeared, the review reports **No unpublish: changed or gone** instead of removing another record; refresh or reopen from the exact intended context and inspect it again.

To request changes, open the review in a browser, add comments and choose **Request revision**. The list and CLI don't send revision requests.

Unpublishing revokes that artifact link and deletes its saved feedback. It cannot recall any follow-up or other input already sent to Pi. Only the owner can remove a key. A new publication after removal has a new link and cannot use a revision request for the old one. Park, stop, attach, daemon restart and General `/new` preserve artifacts; removing the actual creator unpublishes its bundles. Deleting a worker does not remove a director's copy. Remove a key with `demi data artifacts remove --creator <creator-agent-id> KEY`. Copy files elsewhere before deleting a record if needed; there is no source or publication backup.

Supported content is static HTML, Markdown (including supported Mermaid), UTF-8 text, CSS and local raster images. Scripts do not run, external references are inactive and network-bearing styles are unsupported; export JS-dependent sites statically. The store holds disposable previews, not sources or backups; live payload is limited to 512 MiB and the SQLite file to 640 MiB before transient journals. Removing a publication may not shrink it. Staging is not a disk quota; if a reaped creator's stage cannot be verified, Demi leaves those inputs and logs a warning while unpublishing the artifact.

**Keep links private.** The viewer uses HTTP without login. Anyone who can reach it and has a copied link can read the latest published edition for that receipt and submit feedback; same-key republishing reuses the link, and the catalog also links to every artifact. A list copy is tied to the selected receipt and current navigation scope, not pinned to an edition. Use loopback or a trusted network only, never expose the port publicly. Unpublish and recreate previously shared keys before enabling hosting. Agents run with your Unix authority.

For a remote loopback viewer, forward the same port to the browser device and keep SSH open:

```sh
ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:4873:127.0.0.1:4873 owner@buildbox
```

A laptop tunnel does not serve a phone; the phone needs its own forwarding support, and some mobile SSH apps pause in the background. Use the receipt URL as-is.

### Annotate an entry

Enable **Comment mode**, select a target once to outline it and again to edit;
keyboard users Tab to it and press Enter twice. To annotate part of a block,
select text and choose **Comment on selection**. Check the quotation and
choose **Save**, or press `Meta+Enter` in the comment editor (⌘ on Mac,
Super on Linux). This saves the comment locally without submitting the review.
Esc or clicking outside closes the editor but keeps a typed draft in this
tab. Choose **Comments** → **Resume draft** to continue, or **Cancel** to
discard it. Turn Comment mode off to follow links. Older editions without a
review rendition remain readable.

A gray outline marks a verified saved target. Choose **Comments** to read,
copy or reveal it. Saved comments stay in this browser profile at this
origin (including the port). Recreating a key starts a new notebook.

**If the review changes while you're commenting**, save or copy what you're
typing **before reloading** the same link. Unsaved editor text lives only
in that tab. If another tab has already updated the notebook, copy your
draft instead of overwriting those changes. **Copy all** is also available
in the editor after a failed save.

On reload, Demi reattaches unsent comments to unchanged targets that were
unique in both editions of the same entry. A selected phrase can repeat:
the entire block must match, with the selection at the same offsets. Edits
to other paragraphs or shifts in line numbers needn't break the match.
For a changed, missing or duplicated target, or an older comment without
enough evidence, the earlier quote stays available. Use **Reattach** to
choose and confirm a new target or **Copy all** to keep the text. Reloading
never sends feedback or moves a previously submitted batch.

### Submit a review

In **Comments**, verify the numbers and creator. Choose **Request revision** to let the creator update this edition once in response to the listed comments. Choose **Send comments only** for notes or approval without permitting an update. Each sends the batch together for one follow-up from the exact publisher. If the publisher is a project lead or worker, the review goes directly to that agent without switching project handling or routing through General. A parked or idle publisher may start; a busy one gets a follow-up without interrupt. “Sent to the agent or queued” means accepted input, not completed work.

A published edition stays fixed until that creator actually receives a revision request for it and publishes a changed bundle in the same follow-up. Retrying the same title, entry and effective selected files returns the existing receipt and leaves annotations alone. A different edition uses the same link. Two requests for the old edition cannot replace it twice. Ordinary chat, approval, comments from older pages and **Send comments only** don't unlock publication. Anyone with the link can request a revision; this does not identify the sender or authorize anything outside the review.

If the follow-up ends, is interrupted, receives other input or loses delivery evidence, a later turn cannot use that request. Pi compaction can also close the request, even just before the follow-up starts. Check the current edition and the creator's chat. If changes are still needed, add comments to the current edition in the browser and choose **Request revision**. After upgrading, relaunch the publisher with the matching bridge before requesting a revision.

“Delivery held” means the batch was not sent. In Demi, check for open decisions, a stopped or attached publisher, held input, compaction, or a coordination change. After resolving the blocker, use **Retry delivery** on the unchanged batch for the current edition. **Check receipt**, when offered, only checks the stored outcome. If delivery is unconfirmed, check the publisher's chat and held input; do not resend. If the edition changed or the original batch no longer matches, keep or copy the comments and review them against the current edition. Nothing retries on reload or restart. The viewer sends one batch of up to 64 KiB JSON, never a partial review. If there isn't room for the batch or its receipt, use **Copy all** before shortening or deleting comments. Submitted batches remain through republishing but are deleted with the artifact. Removing an artifact cannot recall input already delivered to Pi.

With artifact hosting and ntfy set up, optional [artifact-link alerts](#phone-notifications) put the exact review link in the tap target. Only enable this for a trusted notification server and topic.

## External review

External review is TUI-client-only. Configure `[review] command = ["tuicr"]` in `$XDG_CONFIG_HOME/demi/config.toml`; use the [tuicr 0.30 CLI](https://github.com/agavra/tuicr/blob/v0.30.0/docs/CLI.md), including its startup marker and saved-review JSON commands (Hunk is unsupported). Use zmx 1.0.2; the TUI honors `DEMI_ZMX_COMMAND`. No daemon change is needed.

```toml
[review]
command = ["tuicr"]
```

Choose the chat of the original worker that owns the isolated workspace and press `Space p e`. If the lead has no workspace, open Overview and press Enter on the direct worker that owns the workspace. Highlighting a worker does not retarget the command. This shortcut does not resolve a workspace created by a deeper descendant.

Demi verifies its managed workspace and compares the linear, conflict-free unlanded stack on local `trunk()`. The dispatch base must already be in that history; it will not guess a diverged base. Trailing empty commits are omitted; unsafe or empty ranges are reported. Demi does not snapshot, but tuicr's native JJ commands may snapshot or update a stale checkout.

In tuicr, put the cursor on a changed line, press `c`, write a note and Enter. `Ctrl+\` detaches to Demi and `Space p e` resumes; `:wq` closes the viewer while keeping saved notes in tuicr. The lead's Pi session is not attached or paused. Use a direct TTY because an outer zmx or SSH/mobile client may intercept the detach chord.

On return, Demi imports notes only into the exact reviewed agent/workspace's empty chat draft when that chat is addressed. A different chat, nonempty draft or pending operation leaves notes in tuicr; sending is separate and depends on current project handling. Viewer-relative anchors do not identify a note's commit subset or both paths of a rename, so verify them in tuicr and describe the relevant commit or rename.

Demi remembers one review per TUI, does not adopt unknown reviews or restore them after restart, and never deletes tuicr data. A detached viewer may outlive Demi; list sessions and reattach only an exact live name:

```sh
runtime="${DEMI_RUNTIME_DIR:-/tmp/demi-$UID}"
unset ZMX_SESSION ZMX_SESSION_PREFIX
ZMX_DIR="$runtime/review-zmx" zmx list --short
name='exact-name-from-list'
ZMX_DIR="$runtime/review-zmx" zmx attach "$name"
```

If the viewer is already open, quit in tuicr with `:wq` rather than opening a missing name.

## Native extension panels

Type `/mcp` and press Enter, or use `Space c p`, from General, a project or worker chat. The panel belongs to that chat's exact writer; you don't need to Take over a project. Other offers appear as **Open native panel** in the common slash picker. Opening sends no prompt, wakes nothing and does not attach. A compatible installed producer must offer the native route: Demi does not guess colliding names or open stock Pi's interactive manager in its place. Attach/rejoin can open the interactive manager on the exact Pi session, including a workspace-free lead. Attach does not grant a checkout.

With the compatible MCP extension, changes apply on the addressed session and its future Inherit spawns, whether or not an isolated workspace is requested. An explicit worker MCP selection still wins. You don't need to set up the [New project draft](#owner-led-projects) to use the live panel. Its optional first-run choices do not override later panel changes. For ordinary worker launches, explicit launcher restrictions such as `--no-extensions`, `-ne` or an empty `--mcp` take precedence over a named selection. Otherwise, a named selection requires an extension that declares `--mcp`; stock-only Pi refuses that launch rather than choosing different servers. A writer from a pre-Protocol 10 runtime must be relaunched on its existing session to load the matching bridge; its old `request_workspace` is not a compatibility route to a Protocol 10 daemon. Don't reset the conversation.

In a panel, `/` filters, arrows navigate, lowercase `r` refreshes, and Space or an advertised uppercase shortcut applies immediately. Check the action first: acceptance means work may have started; closing is not undo. **Cancel operation**, if offered, requests cooperative stop, not rollback. If a result is lost, inspect resource state before acting again. If writer cessation is unproved and the lane stays blocked, use targeted [writer recovery](#attach-and-writer-recovery) for the original agent; it does not prove external rollback. See the [producer contract](architecture.md#panel-producer-contract).

## Upgrade and rollback

**v0.1.10 discontinues Topics and switches to Protocol 10.** The daemon
rejects Protocol 9 clients and bridges (including v0.1.9); new clients
don't fall back to Protocol 9. Switch the daemon, CLI/TUI and Pi writers
together. A running Pi process keeps its old bundled bridge until that
writer is relaunched; restarting only the daemon is not a complete upgrade.

1. With the old runtime, let work settle and check queued and held input
   before switching. Save any General or project Topics you need, including
   exchanges and exact operation IDs, plus local drafts and stashes, while
   the old UI is still available. Refused or unconfirmed text may exist only
   in the old TUI, not in Pi; a missing history row is not proof of refusal.
   Resolve uncertain operations without replaying them. Quit attached Pi
   sessions rather than detaching, then close all TUIs.
2. Use `demi agent ls` to identify live writers. Once idle, stop workers
   with `demi agent stop <worker>`. Directors can't park: use
   `demi agent stop --kill <director>` for each idle director you intend
   to stop. Then run `demi daemon stop`. Verify no old writers remain;
   daemon shutdown alone is not proof. If uncertain, stop here. Never
   remove locks or proof files to force a start. The [prior-boot
   confirmation](#attach-and-writer-recovery) isn't available on v0.1.8.
3. Make a consistent [backup of state and data](#configuration-and-state),
   including sessions, workspaces, the artifact database and review bundles.
   Check the older upgrade guidance below if skipping versions.
4. If you plan to choose MCP servers in New project, check the
   [extension and tool allowlist](#project-mcp-requirements) first.
   Keep the same compatible extension for Resume and Attach.
5. Replace the binaries with the matching v0.1.10 build. Verify
   `demi --version` prints `demi 0.1.10`. Run `demi repair doctor` on the
   [intended terminal route](#terminal-features), start `demi daemon` in a
   dedicated terminal or service, and reopen clients. Check `demi agent ls`
   and held input before using
   `demi agent resume <agent>` for each stopped writer you need.
   `--all` targets interrupted or rate-limited agents, not those you
   parked or deliberately stopped. Don't repeat an uncertain send.

**Storage Registry 2–10.** The Registry marker describes SQLite storage,
not the wire protocol. As in v0.1.9, v0.1.10 accepts compatible Registry 2–9
and a valid Registry 10. Upgrading alone does not advance the marker.
Opening the daemon, inspecting the MCP picker or keeping defaults doesn't
activate Registry 10. The first committed New project with an explicit MCP
choice (including all off) does, even if the writer later fails to start.
Deleting the lead doesn't undo the upgrade. Registry 10 must have its
matching MCP creation ledger and receipt count. Demi refuses conflicting
ledger formats or operations; use matching software or restore a backup.

**Topics history.** Protocol 10 removes the Topics API, capabilities and
navigation. Upgrading retains historical topic and submission rows in the
registry and leaves Pi transcripts in their original sessions. It does not
move messages into new chats. The retained rows help identify old exchanges;
they are not an immutable archive. Reparenting still removes old project
metadata and clears the linked lead. In General, use `Space v` to check
**All** for the original transcript. **Quiet** can omit exchanges linked by
exact legacy records. There is no Topics list, history reader or retry path.
Demi doesn't turn old director discussions into project messages or infer
missing links. Don't resend a message just because it isn't in Quiet.

**Reviews.** Opening the artifact database installs a guard against
replacing frozen editions, including from older daemons. Save or copy
comments before reloading a review. An older viewer may refuse a notebook
with newer delivery or reattachment metadata. Restart and rollback don't
replay saved feedback.

**Inbox and alerts.** Only fresh verified blocked reports can add
[handoffs](#project-reports); old reports aren't imported. Unresolved
items return silently after restart. Check Inbox rather than relying on
[desktop](#terminal-features) or [phone](#phone-notifications) delivery.
Existing alert settings apply to owner-needed project questions and
handoffs too.

**Rollback:** Even if the Registry version is unchanged, don't swap just
the binary. Quiesce again. Set aside the upgraded state and data, including
any later work. Restore the consistent pre-upgrade snapshot at the original
paths and use its matching daemon, CLI/TUI and relaunched Pi writers.
Don't point a relocated copy at the live files. Verify the registered
checkouts and their jj stores;
copying directories can change identities used to verify writer locks,
workspaces, caches and artifact staging. If verification fails, stop rather
than forcing reuse. Never edit registry markers or strip ledger rows. In particular,
**do not downgrade a registry used to start projects with files**, even
after delivery. Older daemons cannot interpret outstanding file openings
and lack the history checks described below.

**Coming from before v0.1.8?** Before startup, remove or narrow any
`[director].exclude_tools` pattern matching the reserved `send_ready` or
`cleanup_plan` (including `send_*` or `cleanup_*`). Relaunch writers to
pick up the [coordination tools](agent-interface.md#delivery-and-recovery)
and wake from `wait` on agent steering.

**Coming from before v0.1.7?** A matching runtime is also needed for file
drafts, the unfocused-only alert feed and the conversation and history
checks for [projects started with files](#owner-led-projects).

**Coming from before v0.1.6?** The
[project report](#project-reports) fixes apply to new runs only. Updates
keeps existing cutoffs and does not backfill earlier replies. The
[workspace cleanup](#remove-an-agent-or-workspace) change applies only to
new isolated placements. Existing assignments stay the same. Registry 9
remained the latest format from v0.1.4 through v0.1.8.

**Coming from before v0.1.4?** Private Attach history protection is not retroactive. A session that finished Attach before v0.1.4 may have no record of its audience. Keep the project owner-held if that history must remain private. Use a separate clean project for shared work rather than handing back that conversation.

**Coming from before v0.1.3?** Review existing **New project** leads before relaunching or attaching. They use ordinary Pi tools and extensions instead of the previous planning-only restrictions. New leads record `[defaults].tools` at creation; changing this setting does not retroactively restrict older leads. A lead without a saved MCP choice uses the configured default. Review the Pi launcher’s explicit restrictions before resuming work.

Workspace placement is not a privacy boundary. Like other leads, these projects can explicitly read current conversations in the same director tree, including General, subject to project handling. An owner hold blocks access from outside that project. **Hand back** sends no transcript. Demi withholds raw protected history from the new handler, but new shared work still uses the same Pi conversation and can refer to it.

**Before using Attach on an owner-held project, a live Hand back or archiving a return note**, back up the quiesced registry, session data and workspaces together. Persisting protected runs, questions, private Attach history or an archived transfer receipt advances the registry to 9, preserving independent repository-binding and conversation-rotation state. A failed or uncertain interactive return can require the same history protection even without a settled result. An older daemon cannot open it. Restore a separate backup for rollback; do not edit the marker.

**Before starting the upgraded daemon**, remove or narrow any `director.exclude_tools` pattern that matches Demi's reserved `prior_sessions` tool, including broad patterns such as `*session*` or `p*`; the daemon rejects them at startup.

**Before the first General `/new`**, make a consistent backup of the registry and session data. The first committed reset on compatible Registry 2–5 advances to Registry 6 with conversation ledger and generation fences. A normal open, canceled review or refused reset does not upgrade the marker; later operations do not lower it. Older runtimes refuse Registry 6. To roll back, restore a separate consistent backup, never edit the marker or remove ledger rows.

**Before the first project handler change or New project**, back up the quiesced registry, session data, workspaces and review bundles. Opening the current runtime adds compatible tables without raising the marker. A successful Take over on Registry 2 advances it to Registry 3; Hand back does not lower it, so an older Registry-2-only runtime cannot reuse it. A successful default/Inherit New project create advances an earlier compatible marker to Registry 4 and stores a durable receipt; an explicit model or thinking choice advances to Registry 5 with its options ledger. Reading options, renaming and changing a handler do not activate Registry 5. Older runtimes refuse persisted newer markers. For rollback restore a separate backup, not the live registry.

**Projects started with files.** A restart is not evidence that a queued or held opening was sent. [Check the exact lead before retrying](#owner-led-projects). After any launch attempt on a file-origin lead, even a failed or later public launch, a non-private agent client cannot read the mixed transcript or session name, copy or export the history, or Attach. The owner's access, new delegated work and public results are unchanged. The project name is not private: rename before sharing if the first line of the caption is sensitive.

**Before the first repository-bound New project**, back up the quiesced registry and session data. A successful bound create advances to Registry 7, or Registry 8 if General already used `/new`; the first `/new` after Registry 7 also advances to Registry 8. Opening the picker, refused creates and unbound creates do not activate those markers. Older daemons refuse Registry 7 or 8 rather than dropping saved bindings. Use a matching runtime; do not edit the marker or discard binding records to downgrade.

Protocol 10 operations require the matching daemon; a new TUI does not add them to an old daemon. Restart the daemon and relaunch Pi to load its matching bundled bridge. Protocol 8 removed the old feature-review CLI, TUI, bridge tool and RPCs: remove `publish_feature_handoff` from tool lists or scripts. Legacy `reviews.db` and sidecars are unused and left untouched; preserve them in a quiesced backup if old records matter.

**Older than Registry 2 or unversioned** is a fresh-state boundary, not an in-place conversion. Quiesce writers and clients, back up old state and data, and cut over to fresh separate XDG state and data directories. Old sessions, agents, boards, receipts and publications will not appear. Never point the new registry at an old artifact store: reconciliation can remove bundles without registered creators. Never interchange registry files or copy SQLite files over a running daemon.

General `/new` refuses Pi session paths containing a `..` component before stopping the old writer or changing the conversation; Pi can normalize such a path differently when a symlink precedes it. A symlink in `XDG_DATA_HOME` without `..` is supported. Use an absolute `XDG_DATA_HOME` without `..` for new setups. If a director already has a registered path containing `..`, changing the environment does not update it; leave that conversation in place.

An ordinary `demi daemon restart` interrupts headless work, although a stable interactive attachment can remain in zmx. Reopen clients and explicitly resume the headless agents you want to continue; do not blindly reissue interrupted prompts. Do not let a short-lived `systemd-run` helper auto-start demid: service teardown can kill both daemon and guards. Run `demi daemon` in a dedicated durable service or owner terminal.

## Attach and writer recovery

Attach is exclusive: `Space a a` starts or rejoins the exact session; `Ctrl+\` detaches but leaves Pi in control, and **Quit Pi** returns it to Demi. Use `demi repair attach <agent>` or exact `--id <full-agent-id>`. Switching attached Pi with `/new` or `/resume` is unsupported; Demi resumes its original session. Change persistent model/thinking settings through Demi.

Default attach waits for the turn to settle; answer an outstanding question in Inbox to let it finish. CLI Ctrl+C cancels a still-cancellable wait; in the TUI interrupt the selected agent. `demi repair attach --release <agent>` explicitly ends a pending wait before RPC stdin closes, or ends a stranded lease only with positive writer proof; it refuses a listed live zmx session and does not start Pi. `demi repair attach --force <agent>` interrupts the turn and discards queued input. Check the refusal and daemon log; a free lock, absent PID, zmx disappearance or client exit alone does not prove Pi stopped. Never remove lock or proof files.

If Demi says it couldn't verify that the old Pi process stopped, open the agent’s chat and press **`Space a r`**, or use `demi agent resume <agent>` in an owner terminal. For a director, open General or select its General row in the Project Desk. This targets one existing session. Do not delete the lock, recreate the director or start another Pi on that session.

- **Same boot:** Demi checks the original process and its group. Both must be gone. A live or reused number, inaccessible process or changed PID namespace blocks recovery.
- **Verified reboot:** When the boot changed and the machine identity matches, Resume handles recovery without asking you to confirm. The old PID no longer identifies the previous writer. On macOS, make sure the daemon's `PATH` resolves the system `ioreg` for the machine identity check.
- **Earlier boot, unknown machine:** Older launches can have a boot ID but no machine identity. If the TUI asks, verify the named agent's old session is closed everywhere before confirming. Press `y` to confirm, or Esc to cancel if unsure. In the owner CLI, use `demi agent resume <agent> --confirm-writer-stopped` only after this check. Two writers can damage the conversation. This option is for one agent, not `--all`.

These checks require the original lock and matching launch, session and direct `pi` command. The executable must itself be the writer, not a wrapper that detaches a child. A held lock, active attach, known machine mismatch or invalid evidence cannot be overridden by confirmation. A launch missing its entire process-group record still requires an independently verified, backed-up offline cutover. Never copy an attestation between runtimes.

Recovery preserves the old witness and records `group-gone`, `rebooted` or `owner-verified-stopped`, not a fabricated exit. Startup, sends, tree operations, resume-all, attach and destructive operations do not initiate repair. See the [attach host contract](../crates/demi-daemon/ATTACH.md) for caller integration details.

## Remove an agent or workspace

A dispatch receipt means the daemon **accepted** a worker, not that JJ or Pi started. An invalid base fails before registration. An accepted worker may be queued or starting when JJ creates its checkout; startup can still fail. Check `demi agent ls` for the state and error. A failed tool call inside a running worker is different: inspect that worker’s transcript. A registered name remains in use until removal, even if startup failed. Check the existing ID before retrying.

Stop the agent and resolve children and workspace users first. In the TUI,
`Space a d` opens Delete for a stopped agent. Depending on ownership, you can
keep the workspace, forget its JJ registration but keep the directory, or
delete an eligible owned directory and cache. The CLI is `demi agent remove`.

If you're handling a project yourself, you can delete its stopped lead
directly, including a Discussion with no workspace. You don't need to hand
it back first. Only you can do this while you hold the project. Deleting
ends the hold without sending the director a note or starting a turn.
Canceling or a refusal leaves the project with you. If Delete warns about
local drafts, copy anything you need before confirming. A successful
receipt discards that chat’s reviewed draft, attachments and stash.

`demi agent remove <agent>` deletes Demi's record and launch logs, never the harness session. By default, an eligible creator's workspace and cache are deleted after snapshot. A parked creator's stale workspace gets guarded `jj workspace update-stale`; recovery or snapshot failure blocks deletion. Save or merge work first; ignored build output is not snapshotted. Never delete a directory Demi did not create.

For new isolated workers under a workspace-free project, the registered project lead handles cleanup, even through a workspace-free intermediate. The lead removes a creator with `forget_workspace: true` after preserving its work, and a joiner without it. An intermediate parent cannot take over that cleanup. During live handback, a fork from the managed checkout may say `retry after private run` while the recorded lead finishes private work. Wait for that work to settle before retrying.

Existing records keep their original assignment: if the lead is refused, the owner can check `parentId`, `workspaceCreator`, `workspaceProjectLead` and `lifecycle` in `demi agent ls --json`, then run `demi agent stop <id>` if needed and `demi agent remove <id>` on the exact disposable worker. A failed create with no directory needs no manual JJ cleanup. If Demi cannot verify a leftover directory, inspect it rather than forcing deletion.

For a managed descendant with a live workspace, you cannot remove its
creator and keep the checkout. This includes a new isolated implementation
under a workspace-free lead. To keep the checkout, leave the stopped creator
registered. Otherwise, preserve the work first, then remove the creator and
delete its workspace together.

Where available, `--keep-workspace` retains the workspace and eligible cache.
Removing a shared-mode agent or joiner removes only that user; any other
registered user, even dormant, blocks cleanup. To forget the JJ working copy
later, wait for all users, preserve the work and run
`jj workspace forget <name>` in the repository. Demi will not delete a
directory after ownership is relinquished; the TUI's **Forget** choice
still requires a successful snapshot.

Admission-time stale recovery applies only to a verified managed creator in an eligible workspace. JJ may save unsnapshotted edits in a separate commit; inspect `jj log -r 'divergent()'` and `jj log -- <edited-path>` if needed. If Delete refuses, inspect the exact checkout and history. A cache warning may mean source deletion succeeded; combined removal retains the creator record if cache deletion failed. See [build output and cache](#build-output-and-cache).

## Cut a release

1. Set `[workspace.package].version` in `Cargo.toml` to the next stable `MAJOR.MINOR.PATCH` and refresh `Cargo.lock`. Let the [release workflow](../.github/workflows/release.yml) pass the full Linux x64 suite and build/smoke-test all native archives; then land the reviewed commit on canonical `dfontana/demi` `main`.
2. As repository owner, verify `origin` is `dfontana/demi`, `main@origin` is the reviewed commit, and the version has no existing tag or release. Create and push only its lightweight tag:

   ```sh
   jj git fetch --remote origin
   jj log -r main@origin
   jj tag set v0.1.10 -r main@origin
   jj git push --remote origin --tag v0.1.10
   ```

3. Watch the `release` run. Publishing requires a canonical owner tag push, passing tests/builds, a tag directly on the tested canonical `main` commit, and no existing draft or release. It uses the repository workflow token; no custom secret is needed. PRs and manual runs only upload build artifacts.
4. Verify a published—not draft or prerelease—release with exactly these archives, each containing only `demi` at its root:

   - `demi-x86_64-unknown-linux-gnu.tar.gz`
   - `demi-aarch64-unknown-linux-gnu.tar.gz`
   - `demi-aarch64-apple-darwin.tar.gz`

   Smoke-test that public version, e.g.
   `mise exec github:dfontana/demi@0.1.10 -- demi --version` → `demi 0.1.10`.

Do not pre-create a release, move a tag or edit assets during a run. If a failed run left a draft, verify its origin, delete only that draft (keep the tag), then rerun the failed job. Fix a bad published release with a new version/tag.

Linux archives use glibc; Ubuntu 24.04 is the prebuilt baseline. Older Linux, Intel Macs and musl/static-musl runtime are unverified; build from source elsewhere. Native CI smoke tests cover Linux x64/ARM64 and Apple Silicon macOS 15; that is not the owner's interactive macOS check. The special v0.0.1 workflow also checks its macOS writer-guard warning.

## Build output and cache

Keep build output outside each working copy so jj does not snapshot it, and never share one Cargo target between different working copies: Cargo can reuse binaries from another checkout. Demi creates scoped output at admitted launch under `$XDG_CACHE_HOME/demi/scopes/v1/` (default `~/.cache/demi/scopes/v1/`), not while dispatch is queued. Registered workspace members share their workspace scope; other workers in JJ get a scope per canonical checkout root; directors and non-JJ launches have no managed scope. Cargo output defaults to `$DEMI_CACHE_DIR/target`; disposable test output goes in `$DEMI_SCRATCH_DIR`; temp-aware tools receive scoped `TMPDIR`, `TMP` and `TEMP` by default.

A matching repo setting overrides `[launch.env]` and scoped defaults. Managed workspaces match their owning repository path; external checkouts match their canonical checkout root. For example:

```toml
[repos."/absolute/path/to/repo".env]
CARGO_TARGET_DIR = "{cache}/validation-target"
```

`{cache}` expands to the current scope. Protected Cargo/temp overrides must stay inside it without symlinks or parent traversal; an explicit temp override must already exist. For system temp set `system_temp = true` in `[launch]` or the matching repo table. Restart the daemon for config changes; existing processes keep their environment. A shell build is not registered as a Demi writer, and routing is not a sandbox, quota or eviction policy.

List and preview a scope by exact ID, then apply separately:

```sh
demi repair cache ls
scope_id='replace-with-an-id-from-the-list'
demi repair cache prune "$scope_id"
```

Review the exact scope and clear blockers before applying:

```sh
demi repair cache prune "$scope_id" --apply
```

Prune preserves source, sessions and durable state. Stop live/queued users, return attach leases and ensure no out-of-band build uses the scope; idle Pi blocks prune, and external checkouts require clearing dormant claims. The next scoped launch starts cold. A cache left by `--keep-workspace` can be pruned separately; default eligible-creator removal also attempts it. Never remove proof files or mount other storage into a scope; Demi refuses substituted paths and unmanaged directories.

If source removal succeeds but cache cleanup does not, preview the exact scope above. A changed cache root or namespace requires the original directories at the recorded paths, with their original filesystem identities. A copy, even with the same generation marker, does not qualify. If those directories are unavailable, Demi cannot prune the copy. With the source gone, the owner can still run `demi agent remove <agent> --keep-workspace` to finish removing the retained agent while leaving the workspace cache and its registry entry untouched.

- **No pending forget:** if the parent check failed before cache deletion started, repeating agent removal cannot delete the cache. Once the original directories are available and the preview shows no blockers, prune that scope explicitly with `--apply`, then finish removing the retained agent.
- **Pending:** a delete was recorded, not necessarily completed. Resolve blockers before retrying. For interrupted combined removal, repeat that removal with the source path still absent. The owner can also retry the exact scope with `--apply`, even if the cache leaf is already gone under the verified parent.

## Phone notifications

ntfy alerts are optional. Add this to daemon config and restart it; `curl` must be on the daemon's `PATH`. Subscribe to the same server and topic in the ntfy app.

```toml
[notify.ntfy]
server_url = "https://ntfy.sh"
topic = "replace-with-a-long-random-topic"
# Optional; defaults to 90. Set to 0 to always attempt eligible settlements.
settled_active_grace_seconds = 90
# Optional; only enable on a trusted server and topic.
# artifact_links = true
```

`server_url` and `topic` are required or omit the section. Use HTTP(S) without credentials, query or fragment, and a topic of 1–64 ASCII letters, digits, underscores or hyphens. Prefer HTTPS and a long unguessable topic; ntfy.sh topics are public. Alerts are best-effort. Director notices contain only a name and generic status; they cover headless questions/errors and successful quiet-tree settlement, not worker settlements alone. An attached director has no live question/error feed, and attachment prevents a quiet-tree alert. Owner-needed project questions and blocked handoffs also get generic Inbox notices, without project names or text. A pending blocker does not generate a second quiet-tree success notice. A real decision already surfaced for the exact result can leave an unresolved handoff in Inbox without another alert. Reconnecting does not replay alerts.

The daemon skips a settled push after owner-TUI key input, paste, click or scroll during `settled_active_grace_seconds`. Activity reports are best-effort; with SSH open, a locked phone may still get a push if no recent input was seen. Skipped alerts are not sent later. Set grace to `0` to attempt each settlement; questions, blocked handoffs, errors and rate limits are unaffected.

With artifact hosting enabled, `artifact_links = true` attempts one generic **Artifact published** notice for each new edition, even while you are active. An unchanged retry or refused edit does not send a notice. Its tap target carries the capability URL; delivery is not retried. If the bridge loses its reply, check the artifact list before retrying. Requires curl 7.55.0 or newer; the phone must reach the viewer, and loopback needs forwarding on the phone.

Enable artifact alerts only for a trusted ntfy server/topic. Anyone who can read the message can use the link; ntfy may retain it or expose it to subscribers. HTTPS and subscriber restrictions help, but an unguessable public topic is not access control; Demi sends no ntfy credentials, so the server must allow unauthenticated POST. The viewer still uses HTTP. Disabling alerts stops future sends but does not revoke old links; unpublish the artifact.
