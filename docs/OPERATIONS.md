# Operating Demi

## Configuration and state

Demi uses XDG paths on Linux and macOS. Configure it in
`$XDG_CONFIG_HOME/demi/config.toml` (default `~/.config/demi/config.toml`).
For example:

```toml
[director]
name = "Demi"
exclude_tools = ["subagent"]
```

The optional name affects the primary director, not its Pi `/name` label or peer names. To reset a previously configured name, set it explicitly to `"director"`; removing the key keeps the saved name. Excluding the Pi `subagent` tool from directors keeps their delegation in Demi, not in a second orchestrator. Other than `[limits]`, which reloads live, config is read at daemon startup; expect launch settings to affect new processes, not an existing Pi session.

- For diagnostics, look in `$XDG_STATE_HOME/demi` (default `~/.local/state/demi`), notably `demid.log`. The state directory also holds the agent registry. Back up a consistent SQLite database (a SQLite backup, or a quiesced copy including applicable WAL state), not just the main file of an active writer.
- Pi session files and linked workspaces are under `$XDG_DATA_HOME/demi` (default `~/.local/share/demi`). Logs and build caches are not substitutes for session files or source backups.
- The socket and Demi's zmx runtime default to `/tmp/demi-$UID`. If overriding with `DEMI_RUNTIME_DIR`, keep the path short. For alternate executables or wrappers, set `DEMI_PI_COMMAND` and `DEMI_ZMX_COMMAND` as nonempty JSON argv arrays in the daemon environment, not shell snippets.

## Find an action after upgrading

Press keys in sequence, not together. **Space** shows commands for the
current target; **`?`** shows local keys. Leave Insert first. On a phone or
SSH client that intercepts modifiers, use the visible menu and key hints.
Completing a routine action chord is the command; it does not open a redundant
review. If Demi shows a consequence review, check its exact target, scope and
effect, then use the displayed accept key (or button, where clickable). Esc
closes a review before acceptance; it does not cancel an operation already
sent.

| I want to… | Before → now |
| --- | --- |
| Start fresh with the same director | In General, `/new` then Enter opens the named review. Enter starts fresh; Esc cancels. [What changes](#starting-fresh-in-general). |
| Add a director | `Space g` then `n`. Optional repository-board access is in the creation dialog. |
| Start an owner-led project | `Space n` in General, or `n` at the top of `Space w`, opens a blank local draft under that exact director; opening creates no project or session. Use `/model` or `/thinking` plus Enter, or Normal-mode `Space c m` / `Space c t`, for draft-local launch preferences. Use `/repo` or Normal-mode `Space c r` to choose an optional JJ implementation source. Enter sends only while the exact visible `Enter send` action is present; otherwise the draft stays local. See [lightweight projects](../README.md#owner-led-projects). |
| Start a project discussion | On a regular existing project, use `Space p n` from its Overview or exact chat. A lightweight lead's own chat is its project discussion; it does not offer a second director-topic send. Existing director-origin discussions are read-only. See [project discussions and send evidence](PROJECT-TOPICS.md). |
| Change who handles a project | From the project's Overview, exact chat or descendant chat, use `Space p h`. The visible Project action is **Take over** when Demi handles the branch and **Hand back** when you do. A clean toggle is immediate; only Take over with a real open request shows **Take over this project?** and **Reviewed request**. Accepting changes the handler only. |
| Check project authority or an uncertain transfer | Use `Space p c` on that exact project. It reads the current handler and, when available, the exact retained transfer receipt; it never retries. A missing exact receipt is unknown, not proof of refusal. |
| See projects, workers or progress | `Space w` → still `Space w`, now the Desk; Enter opens a project's overview, → reveals its workers. `Space u` shows Updates; `Space p f` finds set-aside projects. |
| Change activity view or read a recent notice | `v` / `m` → `Space v` / `Space c n` (when a fresh notice is available). `Space c l` goes to the latest chat output, not Issues. |
| Navigate transcript blocks | `,` / `.` moves the previous/next selectable block heading to the top, including short final links. Alignment follows reflow and older pages; manual scroll and `Space c l` (**Jump to latest**) stay separate. |
| Inspect the addressed session or its MCP routes | `Space c u` opens **Identity & usage**; `Space c p` opens the [native MCP manager](PANELS.md) when available. Pi still defines the `/model` scope. On a lightweight project, press `Enter` on the exact worker in Overview to open its chat, then use `Space p w`; a highlighted row alone does not retarget commands. |
| Stash or restore a draft | In Normal mode, `Space c s` toggles the exact chat or topic draft immediately, with no popup or Enter. It restores only into an empty composer and keeps both drafts if both slots are filled. Modifier shortcuts still work. Stashes aren't saved when the TUI exits. |
| Review work or copy an artifact link | `Space e` / `Space a` → `Space p e` / `Space p a`. For a lightweight project, open the exact implementation worker chat from Overview with `Enter`, then use `Space p e`; highlighting a worker does not retarget review. Artifacts use the highlighted Desk project or addressed chat subtree as shown. Boards still use `Space b a` (agent) or `Space b r` (repo). |
| Manage one session | `Space a` opens Agent. `Space a a` attaches/rejoins immediately and shows the existing handoff progress; `Space a r/p/w/c` immediately resumes, parks, wakes, or compacts the exact agent when eligible. Resume shows `Resume · <name>` with `r resume` only when it may release held input. Kill `Space a k` still requires Enter; Delete `Space a d` keeps its separate choices and review. |
| Manage a branch of sessions | `Space t` scopes to the addressed agent and its registered descendants. `Space t r/p/w/c` immediately acts on eligible members of that exact branch. If Resume may release held input, `Resume tree at <name>` shows a painted `r resume` review naming only the affected eligible members; it does not submit input to skipped or ineligible members. Interrupt `Space t x` still requires Enter. Wake is promptless and never releases held text. |
| Set a project aside | `Space p s` immediately sets aside the exact project locally and returns to its Desk Set aside row with `… set aside · work continues`. Work and handling do not change. `Space p f` shows the set-aside list. |
| Quit the client | `Space q` quits a clean TUI immediately. If quitting would lose a nonempty unsent local draft or the exact current-TUI operation ID needed to inspect an unsettled handoff or other unconfirmed action, `Quit Demi?` names that risk and `q quit TUI` accepts it. An empty New project composer alone is not at risk. Other active agents or an already attached Pi alone do not trigger a review. Quitting the TUI never stops Pi writers. |

Only a consequence review asks for another key after a command chord. When a
painted review shows a same-letter accept key (for example, `q quit TUI` or
`r resume` to release held input), tap that key separately; do not hold it.
Intervening printable input disarms the review. There is no required timed
pause. Explicit repeat events do not accept a review, but a legacy SSH
terminal can report a held key as raw bytes indistinguishable from fast taps.
A Take over review appears only when an open request needs review. Delete,
Kill/Interrupt and explicit send/retry reviews, as well as answer forms and
pickers, keep their displayed controls.

In **Updates** (`Space u`), use `a` on a selected visible progress row or in
its excerpt. The highlight or excerpt advances only after confirmation. The
list wraps to remaining progress; the last excerpt returns to the list. To
acknowledge the progress rows shown on the list in one action, use `b`.
Once acknowledged, progress stops counting in the header and on the project’s
Desk row unless a newer qualifying reply is pending. Decisions stay in Inbox
even when linked from Updates. Transcript disclosure arrows (`▾` expanded,
`▸` collapsed) replace the old read markers. Folds are retained across the
upgrade; browsing and folding don't acknowledge progress.
On terminals that don't report key releases, pause briefly between presses of
the same acknowledgment key; a stream of repeats is ignored.

When there’s confirmed work, a pulse of dots beside the composer’s activity
label repeats every 0.8 seconds. It uses at most seven spare cells; it crops
symmetrically when only four to six cells are free and disappears below four.
The rest of the rule stays still. Set `DEMI_REDUCE_MOTION=1` in the TUI client's
environment to keep the status text without the pulse. Compact address tags
are stable within a TUI session and help distinguish similar labels; use the
full agent ID for shell commands and handoffs.

A wheel report (including a swipe your terminal sends as a wheel report)
moves the highlight one item in lists such as Directors, the Desk, Updates,
and the Inbox list, even when all rows fit. It doesn't open the highlighted
item or confirm an action. In a request form, the wheel scrolls text or
reveals choices without changing the answer.

Boards are pull-only. Esc backs out from a thread to its board, then to the
repository catalog or previous chat. Shell readers can use
`demi data board <AGENT> [THREAD_ID]` or
`demi data board --repo [REPO_ID [THREAD_ID]]`. `--repo` alone lists eligible
boards; page with `--limit` and the returned `--after` cursor.

## Starting fresh in General

Use `/new` **only** in the owner's General composer. It's neither native Pi
`/new` nor `demi agent director recreate`. The latter replaces the primary
director with another identity. Starting fresh is a conversation change,
not deletion, compaction, a stop command or an undoable view switch.

- Let active work, compaction and queued input settle; handle the director's
  own open requests and finish attach or outstanding decisions first. A
  project's handling does not change. Old project discussions remain available
  but share the fresh context. Future deliveries, including worker replies,
  can start a new turn. Nothing is replayed to bring the director up to date.
  Another TUI’s General or discussion send already in flight cannot move
  its draft into the new conversation. If the draft stays visible, check
  its send outcome before deciding whether to submit it again.
- A stopped or unconfirmed writer is not evidence of a successful reset.
  After a lost response, reconnect and check General, Issues and writer
  status before acting; never automatically repeat the command. If a
  startup issue is reported **after** the change committed, the old
  conversation is already archived. Resolve the launch problem; a new
  Send to the director uses the fresh session.
- General and `demi data transcript` show the current conversation. Original
  Pi session files remain under the director's directory in
  `$XDG_DATA_HOME/demi/pi-sessions/` (default `~/.local/share/demi/pi-sessions/`).
  Pi may not write a file before a first exchange. The director-only
  `prior_sessions` tool lists its registered prior files newest first, not
  contents. A page can be empty if files are missing; use the returned
  `before` for older entries. No file is read by discovery. Reading or
  searching later uses the director's ordinary tools and permissions. The
  underlying local files may contain sensitive material, including tool
  output and reasoning. Respect project holds and privacy; treat historical
  material as context, not current instructions or authorization.

## Check before retrying

Use one Project command, `Space p h`, for the exact verified project or its
registered branch. The visible action follows current authority: **Take over**
when Demi handles the branch, **Hand back** when you do. A clean toggle is
immediate. If Take over finds a real open request, it opens **Take over this
project?** and identifies the exact **Reviewed request**; `Enter take over`
changes the handler only. It does not answer the request or send a prompt. An
open or answering request blocks Hand back; resolve it separately in Inbox.
**Answer Once** remains an Inbox decision, not a handler transfer. Taking one
project does not take its neighbors, and already admitted work can still
finish; a transfer does not stop it. A refusal is an explicit no-effect result; an uncertain action may have
applied. Check before starting another operation.

Hand back is quiet coordination only: it sends no note, decision disclosure,
transcript replay or director turn. On a lightweight project, the coordinator
lead remains the owner interaction point; Hand back does not switch the
current chat to an implementation worker or resume one synthetically. A
previously accepted Answer Once or legacy transfer relay is separate from
handler state. If an attempting relay blocks a Take over, honor the refusal and do not
resend. `Space p c` reads current authority
and an exact retained transfer receipt, not live relay delivery. An explicit
director replacement terminalizes only a queued Answer Once as unconfirmed,
retains the settled decision/record and never reroutes it; an attempting relay
blocks replacement.

On the exact project, `Space p c` is the read-only check, not a retry. It
reports the current handler separately from a historical receipt. While this
TUI retains an unresolved attempt ID, the check asks for that exact operation;
without a retained ID it may show only the latest applied receipt, not every
past or unconfirmed attempt. No matching receipt means unknown, not refusal.
A historical legacy receipt may include an **Earlier delivery** status; that is
history, not a current note action. Keep this TUI open if you need to check an
exact unconfirmed attempt: quitting loses its local check ID but does not
cancel a submitted transfer. A recent success banner may be reopened from the
Chat menu with `Space c n` while available; it is only a summary. Don't repeat
an uncertain transfer, project create, discussion send or answer on the
strength of a timeout. For **New project**, a creation receipt proves only
that the lead was created; it is not proof that the original prompt reached
the lead. Check
the actual lead chat and held input before sending anything again. If this TUI
still holds an unconfirmed start, its composer/Desk cue checks status using the
same exact opaque Operation ID; this is a read, not a new creation attempt. A
missing receipt does not prove refusal. The ID and director are shown in the
local Check reminder for diagnosis, but this status-check key exists only in
that TUI lifetime: quitting restores neither the check nor a typed-ID lookup.
If creation succeeded, the durable lead appears in the Desk after restart. Do
not create a second attempt because the local check or receipt is gone; Demi
does not automatically rerun or convert the original prompt. A local **First
prompt** copy is read-only and available only in that TUI, not a delivery
receipt.

Launch preferences are requests for the new lead only. Each field independently inherits unless you choose an explicit value. Model rows are configured/default hints or daemon-recorded observations, not a live Pi catalog; a typed exact `provider/model` is syntactically checked but not advertised as available. Thinking choices are launch syntax, not model-specific capabilities. If the actual new writer does not report an explicitly requested model exactly, the lead may exist while its opening prompt remains held; Demi does not fall back to Inherit or create a second lead. Recover or inspect the exact lead and held input before acting again. Explicit thinking is not correlated-verified and Pi may clamp it. If launch-choice support disappears after an explicit choice was saved, the choice and prompt draft remain local; choose `Inherit` in that field's picker to clear it. Demi blocks sending until the unsupported choice is cleared rather than silently downgrading. A one-component leading-slash token such as `/tmp` is reserved or ambiguous; use prose, `@path` or a slash-delimited absolute path for a path prompt. Unsupported daemon/launcher configurations disable explicit choices rather than applying them to the director.

`/repo` is a draft choice in **New project**, not a prompt command sent to
Pi. Choose an absolute path to the exact root of a registered external JJ
checkout (a linked checkout is allowed). Use `@` completion to navigate
outside the launch directory, or paste the path including spaces. In a blank
composer you can also paste `/repo /absolute/path` or `/repo @/absolute/path`
and press Enter to set it locally. Esc cancels without changing the choice;
`Ctrl+x` in the picker clears it. A non-JJ directory, a checkout subdirectory,
or a checkout or owning store inside a Demi-managed workspace is not a
valid source. If creation is refused, the draft and
selection remain for correction. A new TUI connected to a daemon without
repository-binding support will not send a bound draft as unbound.

The lead remains a discussion session outside the repository. In Overview,
**Repository** identifies the saved source, not a workspace. It does not
change when the path becomes unavailable. An explicit implementation request
still uses normal JJ placement, including dispatch-time base selection and
managed isolation. If the saved checkout or store identity no longer matches,
Demi refuses a new implementation request rather than using another checkout.
Choosing a source is not a trust or workspace grant. There is no retarget
operation for an existing project: use a new draft to bind a different source.

When the exact project chat shows `Alt+↑ recover`, pressing it uses the row's
opaque held-batch marker to return unsent text to that lead's draft. It does
not start a worker, send the text or take from a live harness queue. If the
reply is lost, use **Check held recovery** in Overview rather than retrying:
it reads only the original receipt. A present receipt returns the text to the
exact draft; a missing receipt remains unknown. The check never re-arms or
resends. **Recovered input** shows the latest confirmed copy read-only across
TUI restarts, but does not prove the outcome of a particular unresolved
operation. There is no typed-ID flow, and agent rows do not show receipt
bodies. For an uncertain regular
project-discussion send, inspect that exact topic's history; a message in
General is not part of it. See [project discussion and update
evidence](PROJECT-TOPICS.md).

In General, **Quiet** compacts exactly witnessed native Answer Once messages;
**All** shows the original text. `Space v` switches between these views from
the transcript or the composer in Normal mode. Quiet and All change only the
display; they do not submit or replay an answer or transfer. Unwitnessed text
stays visible as-is. Topic history has no Quiet/All switch.

From an owner shell, `demi repair doctor` checks installation paths without
starting the daemon; `demi daemon status`, `demi agent ls --json`,
`demi data transcript <agent>`, and `demi message inbox ls` help inspect the
runtime and the exact session or request. There is no CLI take/handback
command. With the matching client, `demi message inbox reply <request> <value>`
answers that exact open request once; the CLI is a single-value answer path,
not a general request-form editor. On an authority-aware daemon it sends the
observed revision fence, and the owner may answer while the project stays
delegated. That does not transfer the branch. After a successful Take,
`demi message send <agent> <text>` is accepted for a project only while the
owner is its current handler; the CLI fences the send with the observed
revision, and the daemon rejects stale authority without retry. If the
director handles the project, use `Space p h` and choose **Take over** first. For a
deliberate recovery, use `demi agent resume <agent>` or
`demi agent stop <agent>` on the named ID; `demi agent resume --all` is
unscoped. `demi message interrupt <agent>` can cancel open questions and
clear queue entries; it's not a status check. For attachment problems use the
[attach runbook](../crates/demi-daemon/ATTACH.md).

### Project Desk work status

The Desk's work cue is advisory and prioritizes current evidence separately
from history. Depending on the row and fresh snapshot, it may show current
session/lifecycle activity, `Workspace stale`, `Input held` or `Input queued`,
a verified descendant's `Worker pending`, `Worker attached`, `Worker active`
or `Worker blocked` state, or the latest settled turn. A historical label can
read `Last turn done`, `Last turn failed`, `Last turn aborted`, `Last:
interrupted` or `Last: rate limited`. Selecting a row may show `Last turn #N:
<status>` separately from the current lifecycle. These labels do not prove that
an input was delivered, work is ready, a change is landed or integrated, or a
workspace is safe to delete. A stale snapshot may show `Status unknown`.

A verified workspace cue is only a sample: `Last sampled: N changed files;
integration not checked`. `Workspace stale; integration not checked` is a
warning, not a cleanup instruction. Neither a diff sample nor a settled turn
is evidence of integration or landing; Demi does not infer safe deletion from
work status.

### Unconfirmed chat sends

An ordinary Send without a confirmed receipt stays bound to its original
recipient and exact draft revision. Pressing Enter on that unchanged draft
opens **Send unconfirmed** for inspection; it does not send it again as a
fresh message. Reconnect and inspect the original transcript and queue. Esc,
dismissing the Check reminder, switching away and back, reconnecting, or
starting a fresh General conversation does not re-arm the draft. If General
was reset, inspect the archived conversation, not the new empty transcript.
Only after inspecting, use the visible `r re-arm` action while connected.
Re-arming does not send; a separate deliberate Enter submits the unchanged
text to the current conversation and may duplicate the first send. You can't
accept a review offline. If it shows **State changed**, use Esc and then Enter
to reopen it. Editing creates a different draft revision, but cannot establish
whether the earlier text arrived. Catalogued
slash prompts, including skill commands (not native `/mcp` panel actions),
keep their draft until the matching successful Send receipt; recalling the
identical command after an uncertain attempt keeps it under the re-arm guard
even if the draft revision changes. Separately, chat Send requires a current
event feed and confirmed recipient, so a missing, closed or lagged feed blocks
the attempt even when its command socket is live.

An unconfirmed discussion send keeps its exact topic and operation IDs in
Issues across a fresh General conversation. Inspect the same discussion’s
history. An exact accepted receipt clears only the matching draft revision;
an exact refusal leaves the draft. A missing or still-unconfirmed history
entry is not proof the send failed. A reset does not retry the send or poll
the archived writer.

### Send with held input

When the connected TUI has a current row showing held messages for the
addressed agent, a regular Send pauses for a visible **Send with held input**
review. It shows the observed count and the current draft/mode, not held
message text or IDs; the review reserves no held-message IDs. Here "held"
means Demi-held, unsent input, not Pi's native queue. Press `s` on the
painted, still-current review to release the older held input before this
draft; Esc leaves it held. If the count or lifecycle changes, review again.
**Wake** is promptless and does not release held input; Park/Wake preserve it. A deliberate Send or targeted
Resume is the action that can release held messages. On the TUI, targeted
Resume is direct when it does not risk releasing held input; when `Space a r` may release held input, the TUI shows a target-bound `r resume` review first.

## Uncertain queue changes

Pi reports queue entries as text, not request IDs. If identical inputs, an input transformation or a missing queue event make the sender unclear, Demi can display a message without confirming who sent it. Interrupt or dequeue can report that Pi cleared items whose senders it could not identify. Only attributable text is returned as yours. If some entries were recovered and others omitted, look for a warning alongside the returned messages (in Issue details in the TUI). “Interrupt requested” confirms the request and queue response, not that the turn has already stopped. Check the session and the remaining queue before sending anything again; that warning does not mean the original input ran or that it was safely cancelled.

## Diagnose infrastructure

Run `demi repair doctor` for a read-only report, even before starting Demi.
It shows the effective paths, including the main SQLite file (SQLite may
also maintain `-wal` and `-shm` sidecars), and checks Pi, jj, and zmx. If
configured, it also checks curl for ntfy and the external review executable.
These are runtime programs, not build tools such as Cargo or a separate
SQLite CLI; SQLite is bundled in Demi.

Executable checks use the caller's config, working directory, and `PATH`,
not those of a running daemon or agent. For wrappers, Demi checks only the
first argv entry. “Available” means an executable file was found; it does not
verify versions, interpreters, wrapper targets, credentials, or services.
The daemon check sends a short hello to the selected local socket if present;
it never starts or stops the daemon, opens the database, or lists agents.
Missing tools or an offline daemon are findings, not command failures.
The report uses Demi's TUI palette on terminals. Exact colors depend on the
terminal. Redirected output, an unset or `dumb` `TERM`, and `NO_COLOR=1`
(or any non-empty `NO_COLOR`) produce plain text.

## Review artifacts

Artifact hosting is off unless you add a startup-only port and run
`demi daemon restart`:

```toml
[artifacts]
port = 4873
```

With `host` omitted, the viewer binds only `127.0.0.1` (IPv4). On a trusted
LAN you can opt in with `host = "workbox.home"` (a literal DNS name) or
`host = "{hostname}.home"` in the same table. At startup, demid replaces
`{hostname}` in the first label with the short first label of its own system
hostname and lowercases the result. `{hostname}` alone also works if that
short name resolves on the daemon and browser devices. This is a per-device
name, not a stable alias: after a device rename and daemon restart, fetch new
links, or use a literal DNS alias you manage.

`.home` only works if your router or other local DNS serves it. `.local` is
normally multicast DNS (mDNS): `"{hostname}.local"` works only if the host
advertises that name and both devices resolve it. Demi doesn't publish or
configure names. Use the name from the receipt rather than an IP or alias.

An explicit host must resolve at startup to exactly one distinct IPv4 address
on an active local non-loopback interface. Invalid names, lookup failure or
timeout, a busy port, or an unavailable store leave the viewer unavailable
without falling back to loopback. Dispatch still works and no usable links
are issued. Check `demid.log`, fix the problem, then restart.

1. Ask the agent to prepare a static review. In Pi, put only the files intended
   for disclosure under `$DEMI_ARTIFACT_STAGE/<key>/` and call
   `artifact_publish({key, title, entry, files})`. `entry` must be one of the
   explicitly listed files. Launch or reattach the agent after enabling hosting
   so Pi receives its own stage. This directory is input, not a web root.
2. Select a project in the TUI and use **`Space p a`** for publications by
   its lead and registered descendants. Check the creator and publication
   before copying the link; **Ctrl+R** refreshes the list. Or run
   `demi data artifacts ls [--creator ID]` in an owner shell for current receipts
   and the owner catalog link. Nothing opens a browser automatically. To open
   new reviews by tapping a phone notification, see [artifact link alerts](#artifact-link-alerts).
3. Ask the same agent to publish the same key to revise the bundle. Reload the
   same URL; the manifest is replaced as a whole. A rejected update leaves the
   last successful publication intact.
4. Park, stop, attach and restart retain publications. Removing their creator
   unpublishes them even if the workspace is kept or the viewer is off. Run
   `demi data artifacts remove --creator ID KEY` to unpublish just one key.
   For durable delivery, ask the agent to copy files to a chosen location
   before removing its record. There is no artifact version history.

Use static HTML, Markdown (with supported Mermaid diagrams), UTF-8 plain text
(`.txt`), CSS and local raster images. HTML scripts are not executed; external references are inactive
and network-bearing styles are not supported. JS-dependent sites need a static
export. The store under `$XDG_DATA_HOME/demi/artifacts/v1/` contains disposable
previews, not source backups. The store limits live payload to 512 MiB and reuses
freed pages; the SQLite file is capped at 640 MiB before transient rollback
journals. Deleting a publication doesn't necessarily shrink the file. The
owner-writable staging area is not an OS disk quota. If Demi can't verify a
reaped creator's staging directory, it leaves those inputs alone and logs a
cleanup warning; the publication is still gone.

### Annotate an entry

Open the artifact link to read and follow links inside the bundle. Turn on
**Comment mode** to mark up its entry page. Click or tap once to outline a
target, then pick the same target again to open the editor. With a keyboard,
Tab to the target and press Enter twice. To comment on part of a block,
select its text and choose **Comment on selection**. Check the quotation,
type your comment, then choose **Save**. Esc or a tap outside the editor
closes it without saving; **Comments** lets you resume a typed draft. Turn
the mode off to follow links again. Older publications without a review
rendition can still be read normally.

A gray outline marks a verified target with a saved comment; the active
outline shows what you picked. Open **Comments** to read the list or use
**Copy all**. Choose a comment’s target label to see its reference on the
page. From Read, this opens Comment mode; turn it off to return to the
passive preview. Earlier-version and unmatched labels are plain text. If the
rendition can’t show the exact target, it won’t substitute a similar one.
Use the pencil beside the number to edit or delete the comment instead.
Saving a comment stages it in this browser profile at this viewer origin
(including port). Finish or discard an open edit before submitting. After a
republish, reload and explicitly reattach earlier comments to current targets.
Deleting and recreating a key starts a new set. Copy drafts before clearing
browser data. **Copy all** still lets you send feedback manually.

### Submit a review

Open **Comments** and check the listed comment numbers and creator. **Submit
and continue** saves the listed comments together on the server and requests
one follow-up from that exact agent. It includes the artifact key, edition,
targets, quotations and requests. The browser sends only saved comments
matching this edition. An idle or parked agent can start work immediately.
A busy one gets a follow-up without an interrupt. No agent needs to poll.

Wait for a receipt before closing the page. **Sent to the agent or queued**
means Demi accepted the input. Check the agent chat for actual progress.
Accepted comments leave the draft list. **Delivery held** means Demi could
not admit the follow-up. Check for an outstanding decision, a project
handled by the director, a stopped agent or an active attach. **Delivery
unconfirmed** means a turn may already be underway. Check the creator's chat
and held input before taking action. In either case the comments remain
available to copy. No automatic retry occurs on restart. If the connection
fails, retrying the identical batch returns its receipt without a second send.

Each batch is limited to 64 KiB of JSON. Submitted reviews survive republishing
until the artifact is removed. The store allows 4,096 batches and 32 MiB of
reviews within the overall live quota. Removing an artifact does not erase
input already sent to an agent.

**Keep links private.** Anyone who can reach the viewer and has a link,
including a link issued before this upgrade, can read current and future
revisions and submit work to the creator. The catalog links to every artifact.
Unpublish and recreate previously shared artifacts before enabling access.
The viewer uses plain HTTP without login. Use loopback or a trusted network
only. Do not expose this port publicly. Agents run with your Unix authority.

For loopback mode from a remote daemon, forward the same port on the browser
device (change both values if configured differently) and keep SSH open:

```sh
ssh -N -o ExitOnForwardFailure=yes \
  -L 127.0.0.1:4873:127.0.0.1:4873 owner@buildbox
```

Open the receipt URL as-is. A forward on a laptop does not serve a phone; the
phone needs its own local SSH forwarding support. Some mobile SSH apps pause
when backgrounded.

## External review

Enable one external reviewer in the **TUI client's** `$XDG_CONFIG_HOME/demi/config.toml`
(default `~/.config/demi/config.toml`). Use an argv array, not a shell snippet.
The executable must implement the [tuicr 0.30 CLI](https://github.com/agavra/tuicr/blob/v0.30.0/docs/CLI.md)
including its startup marker and saved-review JSON commands. Use the executable
or a launcher prefix, not additional viewer scope flags. Hunk is not supported
by this contract. Use zmx 1.0.2 (the TUI reads the existing `DEMI_ZMX_COMMAND`
argv override when set); no daemon configuration change is needed.

```toml
[review]
command = ["tuicr"]
```

1. Choose the original isolated project lead and press **`Space p e`**.
   Demi checks the exact lead and its own managed workspace before handing
   the terminal to an existing live viewer or opening the unlanded JJ stack.
   It uses the current local bookmark identified by the repository's
   `trunk()` and requires a linear, conflict-free stack on that bookmark.
   The dispatch base must already be in the bookmark's history; Demi does
   not guess a base for a diverged stack. It omits trailing empty commits
   and reports when nothing is unlanded or
   no safe target can be identified. Demi does not snapshot: unsnapshotted
   files are not in the comparison. Tuicr receives the resolved commit IDs,
   but its native JJ commands can snapshot or auto-update a stale checkout.
2. In tuicr, put the cursor on a changed line, press `c`, write a note and
   press Enter. **`Ctrl+\`** detaches to Demi; **`Space p e`** resumes.
   **`:wq`** closes the viewer and leaves saved notes
   in tuicr. The lead's Pi session is not attached or paused. Use a direct
   tty; an outer zmx or an SSH/mobile client may intercept the detach chord.
3. On return, Demi stages new or edited notes only in the exact lead and
   workspace's **empty** chat draft when that chat is addressed. A different
   chat, existing draft or pending operation leaves the notes in tuicr.
   Return from the same review with the correct empty draft to pick them up.
   **Send** is separate and still subject to current project handling. Opening,
   detaching and quitting the viewer don't send anything or wake the lead.

tuicr owns its saved notes and display rules (including `.tuicrignore`).
Its JSON reports viewer paths and old/new line ranges, but not the commit
subset behind each note or both paths of a rename. Demi labels these anchors
as viewer-relative, not verified line numbers in the pinned endpoints. For
exact attribution, check the lines in tuicr and describe the relevant commit
or rename in the comment.

Demi remembers one review per TUI, including the exact saved file it bound
for its last range. It does not adopt unknown pre-existing reviews or
restore reviews on restart. Saved notes still belong to tuicr. A detached
viewer can survive closing Demi; from a separate terminal, list it with
`ZMX_DIR=<Demi runtime>/review-zmx zmx list --short`. Only attach to the
exact live name shown (unset `ZMX_SESSION` and `ZMX_SESSION_PREFIX`); quit
in tuicr rather than opening a missing name. No cleanup deletes tuicr data.

## Upgrade an existing runtime

**Before starting the upgraded daemon**, remove or narrow any
`director.exclude_tools` entry that matches Demi's reserved `prior_sessions`
tool. This includes wildcard patterns such as `*session*` and `p*`.
The daemon rejects these entries at startup.

**Before the first General `/new`**, take a consistent backup of the registry
and session data. The first committed reset upgrades a compatible Registry
2–5 to **Registry 6**, adding the conversation ledger, current generation
and topic-retirement fences. An ordinary open, canceled review or refused
reset does not upgrade it. Later operations do not lower the marker. Older
runtimes refuse Registry 6. Use a matching daemon/client/bridge thereafter;
for rollback restore a separate, consistent backup, never edit the marker
or strip ledger rows.

General `/new` refuses Pi session paths containing a `..` component before
stopping the old writer or changing the conversation. Pi removes `..` before
opening the path, which can lead to a different directory when a symlink
precedes it. A symlink in `XDG_DATA_HOME` without `..` is still supported.
Set an absolute `XDG_DATA_HOME` without `..` for new setups. If an existing
director already has a registered path containing `..`, leave its conversation
in place: changing the environment alone does not update the registered path.

**Before the first project handler change or New project:** back up the quiesced
registry, session data, workspaces and review bundles. The Project Desk runtime adds its tables to existing **Registry 2** and **Registry 3** state without replacing agents or rewriting Pi history. Merely opening the new runtime does not raise the schema-version marker. A successful default/Inherit lightweight-project create advances an earlier compatible marker to **Registry 4** when needed and records its durable receipt. A successful create carrying an explicit model or thinking choice stores the options ledger and advances the marker to **Registry 5** in that transaction; an options read does not activate Registry 5, and rename or a project handler change neither activates nor lowers it. After a persisted create, older runtimes refuse the newer registry rather than ignoring lightweight-project state. Use the matching new binary thereafter; do not downgrade the live registry, edit its marker or discard its ledgers. Take a consistent backup before the first create so rollback, if required, uses a separate restored copy rather than the live Registry 4 or 5 file.
**Before the first repository-bound New project**, back up the quiesced
registry and session data. A successful bound create records the exact
source and advances the marker to **Registry 7**, or **Registry 8** if
General has already used `/new`. The first `/new` after Registry 7 likewise
advances to Registry 8. Opening the picker, a refused create and unbound
creates do not activate either marker. Older daemons refuse these markers
rather than dropping the saved bindings. Use a matching runtime thereafter;
do not edit the marker or discard binding records to downgrade.

A new TUI talking to an older Protocol 9 daemon doesn't gain authority or
topic operations by opening the Desk. Stop the old daemon and restart with
the new binary; a client upgrade alone doesn't replace a running daemon
or a bridge already loaded in Pi.

**Older than Registry 2 or unversioned:** this is a separate fresh-state
boundary, not an in-place conversion. Quiesce all writers and clients and
back up their state and data directories. For that cutover, use fresh,
separate XDG state **and data** directories; old sessions, agents, boards,
receipts and publications won't appear in the new registry. Don't point a
fresh registry at the old artifact store: reconciliation can remove bundles
without registered creators. Never interchange registry files or copy SQLite
files over a running daemon.

An ordinary `demi daemon restart` interrupts headless work. A stable interactive attachment can remain in zmx. Reopen clients and explicitly resume the headless agents you want to continue; don't reissue the interrupted prompt blindly.

Do not let a short-lived `systemd-run` helper auto-start demid: service teardown can kill both the daemon and its guards. Run foreground `demi daemon` in a dedicated service or durable owner terminal instead.

If cleanup of an **interrupted headless Pi** is unproved, use the TUI’s selected-agent Resume or `demi agent resume <agent>`. With the original lock held, Demi checks the registered launch and session. New guards record the actual Pi PID and process group before acknowledging readiness. Both must be absent: a live or reused number, a permission error, an attach handoff, or a mismatched record retains the fence. Recovery checks the boot identity and (on Linux) PID namespace before interpreting PID numbers. If the kernel identity cannot be read, recovery refuses. It only probes groups for the standard direct `pi` command, not custom command prefixes. The `pi` executable must be the writer, not a wrapper handing the session to a detached daemon. No process listing, title, signal delivery, or session copy is involved. Successful recovery leaves an audited `group-gone` proof, not a fabricated exit status.

Older launches and a guard killed before publishing its group may have no witness. In that case ordinary Resume **cannot establish absence**. Only an independently verified, backed-up offline cutover may supply an owner attestation bound to the agent, generation, registered session and original lock identity. Targeted Resume distinguishes that evidence as `owner-verified-stopped`; there is no force command. If there is any uncertainty about whether the original writer survived, leave it fenced. Do not move state into a different PID namespace or copy an attestation between runtimes. Startup, sends, resume-all, agent clients, attach and destructive operations never initiate repair.

For a **breaking protocol or writer-lifecycle upgrade**, first use the **old** runtime to leave attachments and stop all live writers, including directors. Quit Pi rather than detaching. Stop the old daemon with `demi daemon stop` and verify no old writers remain before replacing the binary. In particular, stopping a shim-based daemon alone does not retire its shims. Back up durable state before the cutover. Do not do a rolling restart across this boundary: surviving Pi processes won't reload the embedded bridge, and an older build may not honor a newer writer fence. Quiesce and prove cleanup before rollback as well; do not delete a lock or proof file to force a start.

Protocol 9 refuses older clients and bridges. For durable transcript folds, the wire methods remain `chat.state` and `chat.setBlockSeen`, not the removed `project.leadReplies` or `project.setLeadReplySeen`. Pass the exact block’s returned link ID as `leadReceipt` if present; a changed link requires a fresh state query and a new owner choice. The existing fold and legacy receipt records are retained. `project.leadReplyHistory` remains the paged audit; `project.newLeadReplies` and `project.seeLeadReplies` remain available for compatible older clients but are not used by the current TUI. Only Updates checkpoints drive the progress indicator.

Protocol 8 removed the former feature-review CLI, TUI view, bridge tool and RPCs without replacement. Upgrade the daemon and CLI/TUI together and relaunch Pi with the matching embedded bridge. Remove `publish_feature_handoff` from any explicit tool selections or scripts that reference it. Any legacy `reviews.db` and its SQLite sidecars in the state directory are left untouched and unused; preserve them together in a quiesced backup if you need the old records.

## Cut a release

1. Set `[workspace.package].version` in `Cargo.toml` to the next stable version (`MAJOR.MINOR.PATCH`) and refresh `Cargo.lock`. Wait for the [release workflow](../.github/workflows/release.yml) on the PR to pass the full workspace suite on Linux x64 and to build and smoke-test all three native archives, then land the reviewed change on `dfontana/demi`'s `main`.
2. As the repository owner, confirm that `origin` is `dfontana/demi`, that `main@origin` is the reviewed release commit, and that the version hasn't already been tagged or released. Create and push only the matching lightweight tag, e.g. for version `0.0.1`:

   ```sh
   jj git fetch --remote origin
   jj log -r main@origin
   jj tag set v0.0.1 -r main@origin
   jj git push --remote origin --tag v0.0.1
   ```

3. Watch the `release` Actions run for the tag. The publish job requires the tag to point directly at the tested commit on canonical `main` history. For `v0.0.1` it also verifies the draft contains the macOS writer guard warning. Verify that the [release](https://github.com/dfontana/demi/releases) is published, not a draft or prerelease, and has exactly these assets (each contains only `demi` at the archive root):

   - `demi-x86_64-unknown-linux-gnu.tar.gz`
   - `demi-aarch64-unknown-linux-gnu.tar.gz`
   - `demi-aarch64-apple-darwin.tar.gz`

   Smoke-test the exact published version with mise. For example, `mise exec github:dfontana/demi@0.0.1 -- demi --version` should print `demi 0.0.1`.

This workflow publishes only on canonical owner tag pushes; PRs and manual runs just build and upload workflow artifacts. Publishing uses the same repository's workflow token, with write access only in the publish job. No custom secret is required. The repository and published release archives are public. Downloading an archive does not require a GitHub account.

Don't pre-create a release, move a release tag, or edit assets during a run. The workflow will not overwrite an existing draft or release. If a failed run left a draft, verify it belongs to that run, delete **only the draft** (keep the tag), then rerun the failed job. Fix a bad published release with a new version and tag.

The Linux artifacts use glibc because that is the native build and test environment; a static musl build and its runtime behavior (including clipboard and bundled SQLite) aren't verified. Ubuntu 24.04 is the supported prebuilt baseline; build from source on older distributions or other libc environments rather than assuming binary compatibility.

## Remove an agent or a workspace

Stop the agent and deal with children and other workspace users first. In the TUI, press `Space a d` to open **Delete** for the selected stopped agent. The confirmation still offers keeping the workspace, forgetting it while keeping its directory, or deleting the eligible directory and cache. The CLI uses `demi agent remove`.

Inspect or preserve the work before selecting destruction:

- `demi agent remove <agent>` removes Demi's agent record and launch logs; it never deletes the harness session. By default, it also forgets and deletes an eligible creator's managed workspace and cache. Demi snapshots before deleting. If the eligible creator is parked and its checkout is stale, Delete first runs native `jj workspace update-stale` in that workspace. A failed recovery or snapshot blocks deletion and leaves the agent registered. Merge or save work before deleting; files JJ does not snapshot, including ignored build output, are not kept by Delete.
- `demi agent remove --keep-workspace <agent>` removes the record while keeping the workspace, directory and cache where retention is allowed. Removing a shared-mode agent or a joiner only removes that user; it does not dispose of another creator's workspace. Other registered users block cleanup, including when dormant; use `--keep-workspace` when retaining a co-used workspace is appropriate.
- If you keep a workspace but later want to unregister its jj working copy, wait until its other users are done, inspect or preserve its work, then run `jj workspace forget <workspace-name>` from its repository. Demi does not later delete a directory whose ownership was relinquished. The TUI's **Forget** choice keeps the directory and still requires a successful snapshot, even for a parked creator. See [cache cleanup](STORAGE.md#clean-up-safely) if you only need disk space.

Before a new turn or relaunch in an eligible managed workspace, Demi lets jj reconcile a stale working copy and continues the send or resume. This applies only to a verified Demi-owned workspace used by its creator with no other active or protected Demi users. jj may preserve unsnapshotted edits in a separate commit rather than in `@`; use `jj log -r 'divergent()'` and inspect the relevant commits if edits appear missing.

The parked creator's **Delete** does not start a session. It uses the same native stale recovery as admission, but only inside the guarded deletion. Look for separately saved edits with `jj log -- <edited-path>` in the repository. They may no longer appear in `divergent()` after JJ forgets the empty working-copy side. If Delete is refused, inspect the workspace and JJ history before retrying. Other cleanup still requires manual reconciliation with `jj workspace update-stale` in the exact workspace path.

If recovery fails at admission, the refused immediate send was not delivered; an admitted relaunch may still have held messages you can deliver with an explicit resume after fixing the failure. Demi does not retry prompts automatically or inject restore or abandon commands.

A cache warning can mean source deletion already succeeded. Inspect the message and fix the cause before retrying. Combined removal keeps the creator on a cache-deletion failure so you can retry that removal.

## Phone notifications

Optional: put the following in the config and restart the daemon. `curl` must be on the daemon's `PATH`. Subscribe to the same server and topic in the ntfy app.

```toml
[notify.ntfy]
server_url = "https://ntfy.sh"
topic = "replace-with-a-long-random-topic"
# Optional; defaults to 90. Set to 0 to always attempt eligible settlements.
settled_active_grace_seconds = 90
# Optional; only enable on a trusted server and topic. See below.
# artifact_links = true
```

`server_url` and `topic` are required, or omit the whole section. Use an HTTP(S) server URL with no credentials, query or fragment, and a topic of 1–64 ASCII letters, digits, underscores or hyphens. Prefer HTTPS and a long unguessable topic: topics on ntfy.sh are public. For immediate delivery from a self-hosted server to iOS, see ntfy's [server-side forwarding settings](https://docs.ntfy.sh/config/#ios-instant-notifications).

Alerts are best-effort with no delivery guarantee. Director alerts send the director name and a generic status, not the question, error details or transcripts. Expect attention for a director's headless questions or failures and for successful completion when its subtree is quiet. Worker settlements by themselves do not send phone alerts. An attached director has no live question/error feed in Demi, and an attachment prevents a quiet-tree alert.

Demi skips a new `Director settled` push if the daemon sees a usable owner TUI reporting a key press or repeat, paste, click, or scroll within the last `settled_active_grace_seconds`. A TUI hands off its terminal without counting activity in the foreground editor or attached Pi. Reports are best effort; an input or disconnect that the daemon hasn't observed yet cannot change a push already attempted. Skipped alerts are not sent later. Questions, errors, and rate limits are unaffected, as are desktop alerts, the Inbox, the bell, and Pi's own notifications.

This is recent input, not focus or phone lock detection. If you lock your phone while SSH stays connected, a settlement within the remaining grace can still be skipped. Quiet reading or waiting without input counts as inactive after the grace expires. Set the grace to `0` if you'd rather receive every eligible settlement.

### Artifact link alerts

With [artifact hosting](#review-artifacts) and ntfy set up, add
`artifact_links = true` under `[notify.ntfy]` and restart the daemon. It defaults
to `false` and requires curl 7.55.0 or newer. When an agent successfully
publishes or replaces a review, Demi attempts one **Artifact published**
notification, even while you're active in the TUI. The title and body are
generic; only the tap target carries the exact review link. Delivery doesn't
delay publication and isn't retried or replayed.
A rejected publication doesn't send this alert. If the bridge loses the reply,
check the artifact list before retrying: a commit can succeed without a tool
receipt, and publishing again is a revision.

Tap the notification to open the review in your browser. The phone must be
able to resolve and reach the viewer at the address in the receipt. A loopback
link needs forwarding on a different device. Demi uses ntfy's
[standard click action](https://docs.ntfy.sh/publish/#click-action), not a second
action button. Dismissal after tapping is controlled by the ntfy client and OS,
not Demi.

**Only enable this on a trusted ntfy server and topic.** Anyone with the link
can read the current bundle and submit feedback; the link goes to your push
infrastructure and can be retained there or seen by other subscribers. Use HTTPS
for ntfy and restrict who can subscribe; an unguessable public topic is not
access control, and the topic may be visible in local curl process arguments.
Demi sends no ntfy credentials, so the server must allow its POST without them.
HTTPS to ntfy does not change the viewer's HTTP transport; only open reviews on
networks you trust. Turning `artifact_links` off and restarting prevents future
sends; it doesn't revoke links already delivered. Unpublish a review to
invalidate its link.
