# Demi: design constraints and rationale

This is the reasoning behind enduring boundaries, not a description of every command or subsystem. See the [README](../README.md) for the user workflow and the [upstream notes](REFERENCE.md) for assumptions not controlled by Demi.

## 1. Purpose

Demi is a **personal dispatcher, not a harness**. Use the harness's own control channel and session format rather than scraping its TUI or reimplementing its agent loop, provider clients, tools, discovery, prompt/context management or compaction. Pi is the supported harness. Demi's thin bridge exposes dispatch and coordination, not an alternative harness. Don't expand those boundaries or turn Demi into a shared service for other users or their subscriptions without the owner's agreement.

## 2. Product model

The owner directs conversations, not infrastructure. Directors can delegate and receive results and questions in their own trees. Separate director roots allow independent work without mixing context or pausing another conversation. The owner can see all trees; launching a peer is not authority to follow that peer's work. The owner may answer the exact open project request in Inbox whether the branch is delegated or directly handled; the first accepted answer wins, but an answer does not transfer the branch. While delegated, a confirmed **Answer Once** is relayed to the director separately with the exact request and agent IDs; it is settled reference data, not a new request or instruction. **Look at lead** is observation, not owner write authority.

A project is the verified direct lead under a director and its registered branch. The owner changes who handles only that project with one Project command, `Space p h`: it is labeled **Take over** when Demi handles the branch and **Hand back** when the owner does. A clean toggle is immediate. A Take over with an actual open request shows a target-bound **Take over this project?** review with the exact **Reviewed request**; accepting changes the handler, not the request or prompt. An open or answering owner request blocks Hand back and must be resolved separately in Inbox. **Answer Once** is not a transfer. Hand back is quiet coordination only: it sends no note, decision disclosure, transcript replay or director turn. New note-bearing legacy handbacks are disabled; an exact historical receipt is read-only. The toggle changes handling, not the writer lease, workspace, other projects or terminal focus. A project Send by the owner requires the matching current authority fence. Check the current handler separately from the exact retained operation receipt; do not retry an uncertain transfer. Already admitted actions can finish. Do not infer permission from a label, attachment, transcript or lost reply. This is coordination in Demi, not proof of owner intent to land or publish.

A **lightweight project** is one owner-created lead directly beneath the exact selected director. The lead's own chat is the owner-held project discussion; any implementation worker is a child of that lead, not another project lead under the director. The first prompt creates a separate session without sending a turn to the director or creating a repository workspace. It does not offer a separate director-topic composer/send; ordinary project-origin discussions remain available on regular projects. The lead remains the discussion and coordination point and does not become the implementation worker or change its live cwd. Its fixed planning profile permits trusted native `read` and `ls` plus narrowly scoped coordination and `request_workspace`; it has no model edit/exec tools, editor, native attach or MCP. Pi still discovers trusted user extensions, including providers, without trusting project-local resources. The profile is explicit, not inferred from prompt wording. To implement, the lead must request a worker for the exact absolute JJ checkout root, with a scoped task and optional base; a subdirectory is not a valid source checkout request. The daemon requires the exact direct child to have a verified isolated, managed JJ workspace before launch. There is no shared/unplaced/fallback implementation mode. An owner opens the actual worker chat from the Overview with `Enter`, then uses `Space p w` or `Space p e`; a highlighted row alone does not retarget a command. Hand back does not discard or synthesize the lightweight lead's discussion context.

The create receipt proves project creation, not delivery of the original prompt. While the originating TUI retains an ambiguous start, its exact opaque Operation ID can be checked without resubmitting; the ID is not restored for typed lookup after that TUI exits. A created lead appears in the Desk on restart. There is no automatic rerun or conversion of the first prompt. The TUI's local first-prompt copy is read-only, not delivery evidence. The separate held-input recovery is offered only when the exact owner-held lightweight lead is dormant with an opaque held-batch marker, as advertised by `Alt+↑ recover`. It uses that row's marker and restores the text to the same draft without starting a writer or sending it; an ambiguous response never triggers an automatic retry. The Overview's explicit **Check held recovery** reads only the original receipt. **Recovered input** is latest committed returned text, read-only across TUI restarts, not proof about any single unresolved operation; no typed-ID flow exists.

**Demi is not a sandbox.** Tree, workspace and board scopes govern Demi's coordination APIs. Even a restricted planning lead, and every implementation worker, runs with the owner's Unix authority; the tool profile is not an OS sandbox.

## 3. Architecture boundary

Keep harness wire formats in the adapters. The daemon drives a harness through the neutral adapter interface; rendering reads only normalized protocol types, without daemon I/O or terminal ownership. That separation keeps wire churn out of the UI and lets the codec be exercised offline. The TypeScript bridge is installed only for Demi's Pi launches and uses [generated Rust contracts](../bridge/README.md), not a second, hand-maintained wire model.

Keep Linux and macOS first-class using shared Unix APIs and XDG paths on both. No Windows, hand-written OS-specific branches, or service-manager integration. The process model does not promise survival when the launching service scope is torn down, at logout, or at reboot. Keep dependencies pinned rather than vendoring an upstream renderer or editor.

## 4. Process model

The daemon owns headless runs so closing a client doesn't kill the work. **Harness session files are the source of truth.** Demi never edits them. Its registry stores coordination state and its journals serve history, not execution recovery. Persist intent before external work and reconcile against observed state on startup.

The live actor and history reader use the same record decoder and cursor order. Hydration precedes ordinary events in a record; closing events continue the last record’s indexes. Only the live actor processes side effects such as settlements and receipts. History can display records across a gap without treating that gap as evidence.

**Daemon restart and resume:** do not adopt headless writers, replay possibly consumed commands, or resume interrupted or rate-limited turns automatically. A turn may have changed files or performed other side effects before it was interrupted; an explicit continuation must re-check them. Normal admission of previously queued work is not replay. If preparing an admitted launch returns an error before any prompt is submitted, keep previously accepted input for an explicit Send or Resume. A refused immediate Send remains the sender's to retry. Parking idle workers releases harness processes without discarding their sessions.

**Writer proof:** another writer must not enter a session merely because a lock became free or a PID vanished. A killed helper can lose its lock while its child survives. Insist on positive, generation-specific proof. A targeted owner resume can also establish absence of the recorded headless Pi process and group, or consume evidence from an independently verified offline cutover. Neither is a reap receipt. An unresolved writer blocks competing writes and destructive cleanup; don't override it based on a process listing. See [attach](../crates/demi-daemon/ATTACH.md).

**Filesystem:** sockets use a short runtime path to avoid Unix socket length limits, not a tool's temp directory. [State and build output](OPERATIONS.md#configuration-and-state) have different lifecycles; disposable paths are never backups.

**Fresh General:** an owner TUI confirmation binds the root ID and name,
conversation generation, first and latest launch, settled turn and operation
ID. The director actor checks quiescence and (for a running writer) samples
Pi, records a stop intent, closes stdin and requires a clean, positively
reaped generation. The registry rotates the session, archives its old
reference and launch range, and receipts the operation in one transaction.
Before commit a crash leaves the old conversation; after commit an unsuccessful
promptless startup does not roll it back. Neither state authorizes replay.
Launch and settlement numbers stay monotonic. Transcript pages, subscription
cursors and client display caches respect the new conversation boundary;
old receipts and topic submissions keep their original session keys.
An unbound TUI send (General or discussion) with no draft generation
is bound to generation zero for protocol-9 compatibility. The actor checks
it after earlier mailbox commands, so an older TUI can still send before
the first rotation but cannot send into the replacement conversation.
CLI and agent callers retain their omission semantics.

The director's optional `prior_sessions` tool is a metadata lookup, not a
second history store. The bridge supplies no target ID or filename; the
daemon checks the calling director's ledger against its own generated Pi paths
and returns existing regular files only. No transcript parser, proactive recall,
content index or conversational handoff is part of the reset. This is a
trusted local filesystem, not a privacy or access-control boundary over
ordinary file tools.

## 5. Coordination and delivery

**Topology:** snapshots share an index of parent edges, not a definition of membership. The chat chooser may show an orphan or a cycle so it remains reachable. That fallback cannot establish artifact scope or authorize an operation. Live authorization still checks the registry.

**Start race and version skew:** concurrent clients must converge on one daemon, not competing state writers. A running Pi process keeps its loaded bridge. Coordinate a protocol-breaking upgrade across the client, daemon and old writers rather than adding a rolling-compatibility fallback.

**Settlement and delivery:** one live outer turn settles once. Its immutable result has two keys: agent + turn for the reader, agent + launch + settlement sequence for idempotence. A route refers to that result, not another copy of its text. A turn without a parent remains available to an owner wait but is not pending push work. Results marked private during owner handling are not made claimable by the director's wait simply because the project is handed back; the transfer does not replay them. A replacement director can inherit a delivery destination, never the evidence of who was related at settlement.

Owner agent rows carry only the latest recorded settlement's turn number and status, independently of current activity or result delivery. A normally ended turn is historical evidence, not proof that later input completed or that work was integrated. Workspace diffstat is a separate sample, not linked to any settlement.

Wait and push select unreserved route IDs before loading any result text. A wait takes results in its scope; push skips results covered by **any** active wait. Explicit targets are authorized at entry. A default owner wait covers everyone; a default agent wait follows the current registered subtree, including descendants dispatched while it waits. Loading the selected batch rechecks pending state and, for push, the recipient. Wait keeps global arrival order; push keeps arrival order within each recipient.

**Receipts:** a reservation excludes competing consumers until acceptance or cancellation. A wait claims results after writing the reply. A headless push waits for the correlated harness receipt (consumption for a queued follow-up); an attached push requires a connection-bound acknowledgment per kind. Cancellation releases unaccepted mail for redelivery. A question notification is not an answer: the answer itself commits on a correlated stdin write. That same write is not enough to confirm a prompt. A lost reply after a write can leave its outcome uncertain; inspect before explicitly retrying a mutation.

**Mutation outcomes:** the TUI distinguishes **not attempted** (for example, the worker did not accept the command), **refused** (the operation was checked and rejected before its effect), **confirmed** (its own receipt), and **unconfirmed** (the effect is possible or incomplete). The RPC boundary carries positive no-effect evidence; a generic daemon refusal can also mean a lost actor reply. Never infer the outcome from wording. A chat refusal can still mean the painted state is stale. Refreshing that state does not retry the write. A failed follow-up check cannot turn an acknowledged operation back into one that was never attempted.

**Command admission:** the daemon actor declares each command’s attach, outstanding-panel and guarded Tree permissions together in [its policy](../crates/demi-daemon/src/agent/policy.rs). This is not caller authorization. The actor checks the current writer and command-specific conditions at execution, retaining separate proof for a guaranteed pre-effect skip or refusal. Once admitted, each operation still needs its own receipt.

**Readiness:** the actor samples driver, pipe, lease and receipt facts at each decision, rather than caching another lifecycle. A native dialog can warrant Interrupt with no running turn. A parked agent can wake for a push; Attach checks the session's idle/readiness state and reports its handoff progress. Neither a notification’s busy flag nor delivery eligibility proves the session is safe to write.

**TUI ownership:** a submitted draft carries its original chat and revision. Slash resolution decides once whether admission consumes it. Ordinary text waits for a matching Send receipt; a later edit is never consumed by that receipt. Serialized command replies and detached Send, Compact and Tree receipts have separate channels. A read completion cannot release the owner’s mutation slot. A detached receipt must match its operation and target; Tree Interrupt also fences only that agent’s input until cleared text can be restored. A worker that disappears cannot turn an unknown outcome into a refusal or a retry.

**Input during compaction:** `/compact` waits on its own TUI connection, so the owner can keep browsing or operating on other agents. During compaction, an ordinary owner Send can be acknowledged as **queued**, not as accepted by Pi. Only that live writer's queue drains automatically, in arrival order, at new-turn boundaries. Older held messages are not part of this automatic drain. While the compaction queue has unsent owner messages, Alt+↑ takes them back without touching Pi's own queue. Park, stop or restart leave unsent messages held for explicit Send or Resume. A result or question can wake a parked writer without submitting its held text. A definite refusal keeps the text held; an ambiguous handoff is not replayed. The TUI retains a draft if its own `/compact` has not yet been observed by the event feed. Ordinary Send also waits on a separate TUI connection, leaving transcript hydration, reconnect and browsing reads available. The TUI keeps one Send and the existing owner mutation slot occupied until a receipt or error. If Send itself triggers preflight compaction, use another owner connection to submit during that wait.

**Push:** collect results and questions into one turn for a busy parent instead of enqueueing each as its own follow-up model call. Keep owner-prompted results distinct from unsolicited worker results so the parent knows who asked for the intervention. For attached Pi, a matching message event is evidence of processing, not a promise that Pi durably saved the message.

**Boards:** use pull-only notes for contracts and handoffs precisely so writing or mentioning someone does not inject prompts, start turns or notify them. A parent board belongs to the parent and its immediate children, not the whole tree; it goes away with the parent. A repository board is separate: directors qualify through verified dispatch or an explicit owner grant at creation. Distinct linked checkouts of the same verified local jj store can share notes; clones do not. A shared board adds no cross-tree control or result delivery. Notes aren't approvals or proof that a task ran.

**Review artifacts:** the optional HTTP viewer supports one explicit owner action.
It binds IPv4 loopback by default, or one validated local IPv4 address for a
[trusted LAN name](OPERATIONS.md#review-artifacts). The configured origin is
used for links, request authority checks and preview CSP. Only the Unix-socket API can import or remove a publication. It copies explicitly
listed stage files into a bounded, disposable store; no HTTP request touches
the workspace or stage. A random review link identifies the current bundle for
one creator/key pair. Actual creator removal ends that link, not a change in
writer or workspace state. The coordination registry is authoritative over
artifact lifetime; startup reconciliation reclaims orphaned data. Capability
links are not Unix identity or a sandbox. The owner TUI filters one bounded
catalog read by the selected ID and current registered parent/child edges;
a display grouping, agent name or removed parent is not ancestry. Only the
explicit ntfy `artifact_links` opt-in lets a review capability leave Demi in a
phone alert. Send the receipt URL only as the tap target of a generic notice,
after the publication commits. Delivery is best-effort, independent of owner
activity, and not replayed.

**One viewer, two isolated frames:** keep authored content out of trusted
chrome. The same link opens the passive, navigable preview. Turning on
comment mode uses a *different* entry rendition with
inert links in an opaque frame. Only Demi's fixed controller can execute
there. Its targets and the shell's independent text index derive from the
same publication; entry and asset requests name an edition and never fall
forward to newer bytes. A fresh frame-bound channel can propose an indexed
target, not a comment, recipient or action. Hover outlines are local to the
frame and send no message. A first pick outlines its generated node;
repeating the pick proposes it for editing. For pointer input the frame
qualifies the down/up pair, not a browser-generated click that might never
arrive there. The shell must not treat the tail of that gesture as a tap on
the editor it just opened. Saved outlines use a separate set of edition-verified
node IDs from the shell, never note text or paths.
Revealing a saved reference uses the same bound rendition. The shell resolves
the stored anchor against its index; the frame receives only a node and any
range bounds, checks the rendered target, and acknowledges the show request.
A reveal doesn't generate a pick. The shell owns the editor, staged comments,
manual copy and explicit submission. The storage ID identifies an item instance across
replacements; it is not its review capability. An edition
is not a history lookup, nor is a rendered highlight proof of what an author
meant.

**Submit and continue** is a bounded same-origin JSON POST from the trusted
shell. The artifact link carries the ability to submit feedback. The store
checks current anchors, commits the batch and resolves its creator from the
publication. Only the initial insert returns a prompt. Identical retries
read that receipt, even after a replacement. The daemon admits a follow-up
through the owner Send gate and actor policy. It never transfers authority,
resumes stopped work or replays submissions at startup. A saved receipt and
a confirmed Send are separate facts. No network request accepts a recipient,
tool choice or filesystem path for dispatch.

A stylesheet object is not a load receipt (even a blocked request can leave
one behind). Activate only prepared, edition-relative style references, with
load/error listeners installed first. If required CSS cannot load, or admitted
author CSS overrides pointer hit testing, don't offer rendered picks. For native ranges,
check browser text runs against the canonical record; do not store geometry or
claim to verify every painted glyph.

## 6. Harness adapters

Use tolerant decoding and preserve unknown records as diagnostic information, not executable commands. When upgrading Pi, re-check the [upstream assumptions](REFERENCE.md#pi-rpc) and fixture coverage rather than hard-gating untested harness versions. Reuse the harness's skills and extensions as-is; don't add Demi-specific behavior to unrelated extensions.

## 7. Normalized vocabulary

Use ACP-shaped data types for transcripts and interaction forms without treating ACP as Demi's transport or dropping harness-specific lifecycle signals. A displayed assistant response is not necessarily a settled turn: the harness may retry, compact or abort before settlement.

## 8. Attach

Pi cannot turn its RPC process into a live TUI. Attach is an exclusive handoff to a fresh foreground Pi in zmx, not a shared view or a second live writer. Demi continues the original session after return. Display hydration catches up the transcript but does not feed that text back to Pi. [Host contract and recovery](../crates/demi-daemon/ATTACH.md).

## 9. Workspaces

Use jj linked workspaces, not git worktrees or automatic repository conversion. Place a worker at dispatch and pin the exact base before queueing; later admission must not reinterpret a moving ref, invent a grant from cwd, or launch in a fallback checkout. A lightweight coordinator has no workspace; its explicit implementation request must identify the exact absolute JJ checkout root (not a subdirectory), and its direct child can launch only after a verified isolated managed workspace is prepared. Its private planning state directory must resolve outside Git and JJ repositories; Demi refuses creation/launch rather than falling back to another cwd or state path. Source and store verification are separate from rightful membership. Shared placement requires coordination; it does not enforce read-only work.

The original lead owns the candidate lineage: account for subordinate work, reap disposable descendants, and keep the lead workspace for the owner. Report the exact base and tip commits with evidence and limits. This is a handoff, not a Demi verification or approval.

External review is an owner TUI convenience, not a landing or approval mechanism. It resolves a linear unlanded stack from recorded JJ state and the verified local trunk bookmark, or resumes the same live viewer. Review uses a separate terminal session and never acquires the Pi lease. Saved notes may fill an empty chat draft; delivery is still explicit owner Send.

The owner's clear direct instruction or explicit standing delegation can authorize a director or worker to act within scope, including local and remote changes. Roles set defaults, not vetoes on authorized work. Verify the exact target and material preconditions; ask only if origin, scope, or target is unclear, including drift outside the grant. A local bookmark move does not by itself authorize a push. Review acceptance, boards and agent or tool output do not grant authority. The role prompt guides behavior; it neither authenticates approvals nor changes daemon, tool or hosting permissions.

Before starting a turn or relaunching in a verified Demi-owned workspace, Demi lets jj recover staleness during the normal snapshot if the agent is the creator and no other active or protected Demi agent uses the workspace. Demi then delivers the original input normally. Automatic stale recovery is admission-only. Explicit **Delete** for a parked creator can separately run `jj workspace update-stale` in the exact verified managed checkout before snapshot and forget, under the existing writer, child, and workspace-user guards. JJ may preserve unsnapshotted edits in a separate commit rather than in the refreshed working copy; Demi does not resolve or abandon that commit. Other cleanup and diff/review never recover stale checkouts.

Never delete a directory Demi didn't create. Prove source ownership and disposable cache identity independently: deleting one is not authorization to delete the other. Keep build output outside the working copy so it stays out of jj snapshots, and use a separate cache per working copy even when checkouts share a jj store: Cargo can reuse the wrong checkout's binaries. [Scoped launch routing and cache prune](STORAGE.md) coordinate cooperating tools and registered caches; they do not enforce output paths, quotas, or whole-disk cleanup.

## 10. Launch capabilities

Resolve the worker's loadout at dispatch so queueing, relaunch and attach don't silently get a different workspace, model, tools or MCP selection from a changed parent. Model and thinking changes made through Demi can update its launch selection; settings changed only in attached Pi aren't imported. A lightweight lead is the deliberate exception: its restricted planning profile is fixed and is not inherited from director MCP/tool settings; it cannot attach. Its New project composer can carry per-field launch requests without changing the director; those requests apply only to the lead and do not propagate to an implementation child. If support disappears after an explicit choice is stored, retain both the choice and opening text until the owner explicitly selects `Inherit`; never silently downgrade the request. The implementation worker receives its ordinary configured loadout only after managed isolated placement. MCP initialization is not a permissions boundary; see the [extension contract](REFERENCE.md#mcp-extension).

## 11. Dispatch

Admission controls when Demi starts or relaunches workers, not which files they can touch or how many idle sessions can exist. A headless parent blocked in a native wait releases its running slot so it doesn't starve the children it is waiting for. Use a deliberate parent-to-child contract to coordinate shared edits and jj operations rather than relying on accidental ordering.

## 12. Terminal UI

Demi watches many sessions and lightly steers them; attach for the full harness UI. An external viewer borrows the terminal, not the writer lease. Its saved notes remain external; explicit import only stages feedback for the owner to send. The editor is a [Helix-style prompt editor](../crates/demi-tui/src/editor/DIVERGENCES.md), not a general editor or shell. Keep routine tool output compact and expandable; terminal features such as diagrams and clipboard must degrade gracefully over SSH or on clients without the relevant protocol. Keep phone attention per director tree: a success alert means the director and its descendants are quiet, not that one worker happened to finish. At the existing attempt boundary, consume but skip a settled push while any usable owner TUI has recent terminal input. Keep that telemetry ephemeral and connection-scoped: no focus inference, deferred push, or change to other alerts. [Phone setup and privacy](OPERATIONS.md#phone-notifications).

Across the 27 reviewed surface families, choose a renderer policy at the owning view rather than treating every paragraph as Markdown:

- **Documents:** use the existing Markdown document renderer only for fields explicitly designated as display-only prose, with its sanitization, scrolling and reflow behavior.
- **Widgets:** render UI-owned labels, scope, status/severity, consequences, options, disabled reasons and key actions as structured semantic spans/rows. Keep consequential text visible without color; the widget never owns authorization, dispatch or receipt meaning.
- **Literal content:** prompts, names, IDs, paths, board/user text, diagnostics, logs, choices and transport evidence remain literal. Escape or clip only for display; never parse them as Markdown, terminal controls or actions, and never recover payloads or IDs from rendered text.

A screen may combine all three modes on one line. Keep exact scope, focus, copy provenance, hit geometry and accept/recheck logic in the owning page; a shared sheet or row recipe changes presentation only. Do not globally Markdown-render `Paragraph`s or turn a styled label into proof of authority.

Directors switches between roots. **New project** from General (`Space n`) or the top of the Desk (`n`) opens a local unsent composer; only the first explicit submission creates an owner-held lightweight lead beneath that exact director. It starts no director turn and has no workspace. Its own lead chat is the project discussion; it does not offer a second director-topic send. The Desk distinguishes `Discussion · no workspace` from its exact implementation worker(s). Press `Enter` on the exact worker row to open its actual chat, then use `Space p w` or `Space p e`; a highlight alone never retargets a command. The planner requests an isolated managed JJ workspace rooted at the exact source checkout; intent is never inferred from wording, and no fallback or edit-capable worker is used before placement. The private planning state directory must be outside repositories. Existing director-origin discussion records and any old link display remain read-only. Regular project-origin discussions start from their project's Overview or exact chat with `Space p n` and keep their exact immutable lead identity. In Overview the Project menu owns actions; Enter still opens the selected row. `Space p r` opens the existing rename form for the lightweight project or the selected writable discussion, retaining its revision or expected-title fence. Topic names/links are display metadata, not authority. A creation receipt proves the lightweight lead was created, not that its original prompt was delivered. The current TUI's exact opaque Operation ID check is local to that TUI lifetime, never resubmits, and is not restored as a typed lookup after exit; a created lead appears in the Desk on restart. No automatic rerun or conversion is performed. The narrow held-input recovery is separate: its exact-row opaque marker returns text to the same draft only, while **Check held recovery** reads the original receipt without re-arming. The durable **Recovered input** view is not proof about a particular ambiguous operation. Hand back changes project handling without switching the active chat or replacing the lightweight lead's context. Folded branches and Set aside are presentation, not removal or suspension. **Updates** is the only progress signal: the list, header count and per-project Desk label use the same checkpoints. **Inbox** is for open decisions (with shortcuts in Updates); **Issues** is for local diagnostics. None is a proxy for another, for daemon connection state, or for the work indicator. The Desk keeps current lifecycle, branch and input cues separate from historical latest-settled-turn status. Its optional workspace diff is only a last sample and explicitly says integration is unchecked; work status does not prove delivery, readiness, landing, integration or safe deletion. See the [owner guide](../README.md#owner-led-projects) and [project discussion and cutoff evidence](PROJECT-TOPICS.md).

The stable wire identity (`DeliveryId`) names a settled turn, not a delivery attempt. A successful, nonblank lead result freezes its registered director at settlement; a nested result needs a verified parent edge and assistant source. Updates checkpoints are separate from source attribution, the mutable delivery target, claims, waits and recipient acknowledgments. Missing evidence is never backfilled. Navigation, folding and history gaps are not evidence for progress or acknowledgment.

The registry answers `chat.state` once per requested block with its explicit fold and any exact current lead link. The TUI never infers a link from the bounded recent page. A change of director or latest settled turn invalidates earlier pages’ links, including when a reused source falls outside that page. Explicit writes must match the current link (including its absence); they cannot adopt a later settlement. For compatibility, the daemon retains its legacy receipt data, wire methods and passive eligibility checks. The TUI neither polls that status nor submits passive receipts.

Quiet and All are presentations of one normalized transcript and pager for the selected agent. General names the director’s chat in either presentation. Quiet omits thoughts and routine tools; General can also compact verified project progress and link exact topic exchanges. A topic link requires current daemon evidence, not similar text or historical metadata alone. In both presentations the gutter is gray on the selected agent’s own responses, including those labeled as responding to a verified child result. Child results retain colored gutters and explicit attribution. Neither adjacent rows nor matching text or names establish attribution. All preserves the source ordering and routine tool detail. A witnessed `wait` keeps its tool header and local expansion in All; its child result has a separate colored heading and fold arrow below the tool header. An unfolded assistant message with no rendered body gets no heading, spacing or hit target in either view; streaming content can appear in the same item as soon as it renders. Folded headings and verified navigation links are intentional rows. Both views use the same composer, queue and recipient. Reaping a child removes its live routes and project index, not the parent’s independently witnessed correspondence or fold state. The parent uses the verified child ID when a live display name is unavailable; unwitnessed material keeps its original display without getting a child marker.

The owner’s per-chat preference and explicit folds are durable. Transcript Enter or a click on a painted fold arrow (`▾` expanded, `▸` collapsed) requests a desired state for the exact visible block, never a server-side toggle. That fold applies in either view; tool expansion is local layout. Prompts, including the owner’s input and parent dispatch tasks, are not fold targets and any older stored prompt fold is ignored. Owner prompts are verbatim, with no sender heading. An intact agent-message envelope on an agent- or director-origin input gets a display heading and a Markdown body; that origin also covers plain dispatch tasks and does not attest the named sender. The role heading on plain director input does not make it a fold target. Without that origin and the complete envelope shape, agent-message tags stay literal. Neither envelope headings nor legacy result/request labels prove a source link. The user-message role is eligible only with typed provenance for a verified child result, not because it appeared first or had a recognizable sender name. A settlement and its unique assistant source in the same chat address one fold. Source reuse across turns or director lanes is not a link. For wire compatibility, an explicit fold on a uniquely linked settlement in its own lead’s chat also updates the corresponding legacy receipt atomically; it never changes the Updates checkpoint. Folding a copy in the parent’s chat does not fold its original. A selected heading with an unconfirmed fold baseline is underlined rather than reversed. Enter there only refreshes the baseline; changing the fold requires another deliberate action after confirmation. After an uncertain write the UI can query state, but never retries the write automatically. Composer Enter only submits input.

Only a stable typed source ID can supply durable block identity; ambiguous or unidentified material remains visible without an explicit toggle. When the native pager is exhausted, Quiet can show a bounded recent indexed excerpt for a lead settlement without a loaded source, provided the surviving native rows cannot be an unprovable copy. Excerpts are rendered literally and labeled; ambiguous overlap is not resolved by comparing text. This does not import old replies, synthesize messages, or make gaps into receipts. A backward block step can page across Quiet-filtered history until the nearest earlier block, a gap or the start of available history; it is canceled when its chat or viewport changes and does not count as a receipt. Viewport anchors restore by block while it is loaded; reopening a chat can return to the newest page if an older anchor is outside that page.

The Inbox owns its exact request independently of the chat. A closed, missing, or unconfirmed request cannot silently retarget its draft or an Enter press. A terminal status alone may not say who answered or what the winning answer was. The topmost view owns its input; Space opens commands only at a command boundary, `?` shows local keys and Esc backs out. Routine action chords execute directly; opening a menu is not an extra confirmation step. A consequence review is shown only for the current painted target and names what is at risk. Clean Quit, Attach/rejoin, Set aside, and Agent/Tree Resume, Park, Wake and Compact execute on their chord. Quit keeps a review only when a nonempty unsent local draft or the exact current-TUI operation ID needed to inspect an unsettled handoff or other unconfirmed action is at risk; an empty New project composer is not at risk; Resume keeps one only when it may release held input from the exact target or eligible Tree members. Delete, Kill/Interrupt and explicit submission/retry retain their own consent; taking over an actual open request uses its target-bound review. Explicit repeat events do not confirm; legacy byte-only input cannot distinguish a held key's raw bytes from fresh taps. See the [shortcut map](OPERATIONS.md#find-an-action-after-upgrading).

Tree actions snapshot the selected agent and its registered recursive descendants by exact ID, independent of workspace and display grouping. The command remains bound to that exact scope; Demi rechecks branch membership and displayed eligibility at menu-action admission and again before dispatch; the daemon retains its own command-specific guards. Tree calls add a daemon-side eligibility check to the existing owner operations: resume only interrupted or rate-limited without repair, interrupt only live active work or native input outside compaction, and compact only live idle writers with input barriers clear. They do not wake parked writers for compaction or interruption. Park reuses native Park for workers only after the daemon positively confirms idle with input, panel, request and current delivery barriers clear; a row labelled idle alone is not enough. It does not interrupt a turn. Wake is an explicit promptless Unpark, not Resume: only parked sessions with a prior launch and a clear writer/lease can be woken. These eligible Agent and Tree actions run on their chord. Resume adds a `r resume` review only when it may release held input from the selected agent or eligible Tree members; it does not widen the target set or submit to skipped members. A never-launched parked dispatch still owes its original task, so Unpark skips it instead of advancing the launch number. Unpark leaves held input alone, skips pending external work rather than changing its delivery policy, and reports capacity-queued separately from promptless writer startup. Startup is not a health check. Park's receipt requires writer reap and a persisted Parked transition, not reap alone (another owner can supersede Park with Kill). New work can still arrive after either action. The owner client requires a separate daemon capability and uses dedicated exact-ID RPCs, never falling back to ordinary Stop or Resume. One Tree command per TUI uses its own bounded receipt workers (up to eight parallel targets, one for ordered Resume). Compact uses the same per-agent Send fence as the slash command without consuming a draft. An Interrupt queue receipt returns cleared text only to its originating draft, before which Send to that agent waits. That receipt does not prove the turn has ended or prevent more work. A partial batch reports skips and failures; an unconfirmed action is not repeated.

Each kind of feedback has its own lifetime and surface:

- **Notice** reports a result. A banner is temporary; **Last notice** opens a selectable snapshot that stays until closed. A refusal while a form is active belongs with its control.
- **Progress** names the actual operation and target until its matching completion. It appears beside the owning input or request, or below the current pane title when that control is not visible. Connection state and attach handoff progress are independent of other work.
- **Review** owns input for consequential actions, including quitting the client. It names the target, intended action and consequence and waits for a deliberate decision; opening it has no effect.
- **Recovery** starts with a banner but keeps a named **Check** reminder for an unconfirmed outcome. Space then `l` opens the issue reader, even offline. Reading and dismissing a reminder do not verify the outcome or retry an operation. Unresolved entries are local to this TUI session. The reader also shows the current link failure separately while offline. A single selected attempt anchors the list and diagnostic; appends never retarget that selection. `d` dismisses the painted attempt only and advances at once, wrapping to the first if needed. A release re-arms immediately; byte-only terminals need a one-second gap in `d` input. The quiet interval suppresses ordinary repeat bursts, not arbitrarily delayed repeats indistinguishable from taps. `u` restores the last dismissal in this reader. `y` offers the display-safe diagnostic including offscreen text, without the list, connection warning or soft wraps. `e` opens an allowlisted summary of unresolved operations in `$EDITOR` without reading edits back or touching the draft.

Wheel events over scrollable content reveal earlier rows on up and later rows on down. Overlay input stays with the topmost modal; an inline completion popup only owns its own cells. Some terminals translate finger swipes into wheel events. A terminal that sends a left-button drag instead isn't reporting a scroll: drag remains text selection in the transcript and full message view.
