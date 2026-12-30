# Demi

**One terminal to direct many coding agents.** Demi runs [Pi](https://github.com/earendil-works/pi) sessions under a local daemon. Talk to a director, let it delegate into jj workspaces, and watch progress or answer questions from one terminal. You can close Demi without stopping the agents, or hand a session over to Pi's own UI when you need full control.

## Install and start

**Upgrading to v0.1.10?** [Save any Topics you need](docs/guide.md#upgrade-and-rollback)
before switching. Topics are discontinued; the upgrade retains historical
rows but removes the Topics view. Stop the old runtime and writers, back up
state and data (including reviews), then switch the daemon, CLI/TUI and
Pi writers together. Protocol 10 is incompatible with v0.1.9’s Protocol 9.
The Registry version does not change just by upgrading.

Put Pi on `PATH`, along with [jj](https://jj-vcs.github.io/jj/) for linked workspaces and [zmx](https://github.com/neurosnap/zmx) for interactive attach.

The [GitHub releases](https://github.com/dfontana/demi/releases) provide `demi` for Linux x64 and ARM64 (glibc 2.39 or newer, the Ubuntu 24.04 baseline; not Alpine/musl), and for Apple Silicon on macOS (built and CLI-smoke-tested on macOS 15 runners). Extract the matching archive and put its `demi` binary on `PATH`, or use [mise](https://mise.jdx.dev/):

```sh
mise use --global github:dfontana/demi@latest
mise exec -- demi --version
mise exec -- demi
```

**macOS known issue in v0.0.1:** Stopping or attaching to an agent may leave its writer cleanup unproven, blocking later work on that session. Do not bypass the writer fence. Use Linux if you need reliable stop or attach behavior.

Downloads are public. If mise hits GitHub’s API rate limit, download the archive directly from the [releases page](https://github.com/dfontana/demi/releases) or [configure a GitHub token for mise](https://mise.jdx.dev/dev-tools/github-tokens.html).

For older Linux distributions, Intel Macs, or development, build from a checkout with the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml) and a C build toolchain (Xcode Command Line Tools on macOS):

```sh
cargo install --locked --path crates/demi
demi
```

Run [`demi repair doctor`](docs/guide.md#diagnose-infrastructure) at an idle prompt in the terminal you’ll use. Wait for the report before typing. It checks the install and terminal without starting the daemon. The client starts the daemon when needed. Demi supplies its own Pi bridge. The optional [New project MCP picker](docs/guide.md#owner-led-projects) needs a separate compatible extension to apply an explicit choice.

**Clipboard and desktop alerts depend on the terminal**, even locally.
On a direct route, explicit text copies use OSC 52 if the terminal doesn't
advertise OSC 5522. OSC 52 can't confirm delivery. A denied, failed or
timed-out write is never retried.
There’s no host clipboard or notification service fallback. Over SSH, check
the whole route. A supporting terminal can also transfer files into drafts
and show dashboard status. See [terminal features and limits](docs/guide.md#terminal-features)
before pasting or dropping sensitive data.

For repeated optimized builds of both the app and the integration-test helper:

```sh
cargo build --locked --release -p demi -p demi-it
./target/release/demi --version  # adjust if using a custom target directory
```

Local release builds keep optimization but disable LTO and cache incremental work.
CI uses `--profile dist` for smaller release archives; use that profile locally to
match the shipping settings.

## A typical session

1. **I delegate.** I open `demi` and give my director a task and an absolute repo path in **General**. For a change I want to review, I ask it to dispatch one isolated lead in a jj workspace. Placement and the exact base are fixed at dispatch; I tell the lead which work should share a workspace and which needs a separate one. `Space g` opens the **Directors** page. I press Enter or tap a row to open that director’s General. `n` opens **New director** without pausing the others.
2. **I follow the project.** `Space w` opens the **Project Desk**. I expand a lead with Right or its triangle to see the worker tree; Left collapses it. General is my conversation with the director. I open a lead's Overview or use **Look at lead** (`Space p l`) to inspect its chat without taking over; the Overview shows the lead chat and its exact direct workers, while deeper descendants remain in the Desk tree. `Space n` in General or `n` at the top of the Desk opens a local **New project** draft; see [Owner-led projects](#owner-led-projects) for its lifecycle and worker targeting. I check the exact project, chat and handler before writing; drafts stay with their chat. `Space p a` lists [review artifacts](docs/guide.md#review-artifacts) for the current project or worker subtree. From General, I use `Space p`, choose General, press Enter, then `a` to see only that director's artifacts, including those published before `/new`. In a list, Enter asks the machine running the TUI to open the selected link, even over SSH. `y` copies the link and `u` reviews exactly which edition to unpublish. I request revisions from **Comments** in the browser.
3. **I decide whether to intervene.** `Space i` opens **Inbox**. I review and answer the exact request there; an Inbox answer does not take over its branch or send my chat draft. I can steer the exact lead or worker without taking over; while the director handles it, the reply and a prompt excerpt can be shared. To handle a branch myself, I use its Project command `Space p h`; the visible action is **Take over** when Demi handles it and **Hand back** when I do. A clean toggle is immediate. If **Take over** finds an open request, it shows **Take over this project?** and **Reviewed request** before changing the handler; accepting does not answer the request or send a prompt. **Hand back** sends no note or chat message. Live work can finish privately while the director takes over coordination; new shared turns may reuse that context. I use `Space p c` to check the current handler and exact retained transfer; it never retries. A recent success notice can be reopened with `Space c n` while available; it is a summary, not the transfer receipt. [Transfer and recovery](docs/guide.md#check-before-retrying).
4. **I inspect before landing.** On a [review artifact](docs/guide.md#review-artifacts) I choose **Request revision** to ask for changes at the same link, or **Send comments only** to leave notes or approve it. Approving the review does not authorize landing or releasing code. I ask the original lead to fold and reap its disposable workers, keep its own workspace, and report the full base and tip, location, tests and limits. I inspect that pair with jj, or open the project's current unlanded stack with [external review](docs/guide.md#external-review). I land it myself, or explicitly authorize the director or lead to do it. I identify the repo, bookmark and reviewed endpoints; a local landing is not permission to push, and review notes, boards and tool results aren't owner approval.
5. **I leave work running.** `Space q` quits a clean TUI immediately; it never stops the daemon or agents. If quitting would lose a nonempty unsent local draft or the exact current-TUI operation ID needed to inspect an unsettled handoff or other unconfirmed action, Demi shows `Quit Demi?` and names what is at risk; an empty New project composer alone is not at risk. I press `q` on that warning to quit. Other active agents or an already attached Pi alone do not trigger it. To borrow an exact session in native Pi, `Space a a` attaches/rejoins directly and shows the existing `Attaching to …` handoff progress. **Quit Pi** to return the writer; **detaching** zmx (`Ctrl+\`) leaves Pi in control. [Attach and writer recovery](crates/demi-daemon/ATTACH.md).

To interrupt only the agent in the current chat, leave Insert and press
`Space a x`. It acts immediately, without Enter. In General this targets
the director, not its workers. `Ctrl+C` still interrupts in chat. To interrupt
the whole branch, use `Space t x`, review the scope, then press Enter.

### Refer to a file or folder

In Insert, type `@` at a word boundary. For example, `@~/code/repo/file.py` can find `@~/code/repo/src/parser/file.py`. The same fuzzy search works for bare names, `./`, `../` and absolute paths. General and New project start in the TUI launch folder; worker chats start in that worker's current directory. In **Discussion · no workspace** that’s the lead’s private folder, even with a repository selected. Use an explicit prefix there. References are prompt text, **not** attached files.

Use ↑/↓, a tap or the wheel to highlight a row. On a folder, **Enter** finishes the reference with a space; **Tab** continues inside. For `@~/code/repo/`, **This folder** lets you take the repo itself. Tab there highlights the first child. Either key finishes a file. Start a path containing spaces with `@"`. Esc dismisses suggestions without changing the text. Plain Enter doesn't send while completion is open, even with no matches. Send separately when ready; on terminals without key releases, pause a second between Enter presses.

Search respects ignore rules; you can still type an exact ignored path. If results are limited, type a more specific folder. To avoid crawling the machine, completion at home or its ancestors (including `/`) only searches direct children.

### A fresh General conversation

In **General**, type `/new` and press Enter. Check the director's name and
the effect, then press Enter again to start fresh, or Esc to cancel. In a
terminal without key releases, pause a second between presses. This is not
`/compact`: there's no summary, automatic history lookup or opening message.
You keep the same director, projects, workers, access and work in progress.
[Files you've added to the draft](docs/guide.md#terminal-features) stay there
until you send or remove them. Files sent earlier stay with their messages.
Only the addressed director's General session starts fresh. Project leads and
workers keep their own chats; future replies and questions can still arrive.
Other directors don't reset.

The original Pi files stay on disk. When something from an earlier
conversation matters, the director can use `prior_sessions` to find its
own archived files, then ordinary tools to look up only what's needed.
Old text is history, not new instructions or permission. See
[operating notes](docs/guide.md#starting-fresh-in-general) before a
first reset on an existing profile.

### Owner-led projects

Use **New project** when a task should have its own persistent coordinator rather than become part of the director's General conversation. `Space n` in General or `n` at the Desk top opens a blank, conversation-style draft under the exact director. Opening creates no project, session, workspace or director turn. `Enter` submits the first request only while the exact `Enter send` action is visible; otherwise nothing is sent and the draft stays local. The shared Helix editor supports `Ctrl+j` / `Shift+Enter` newlines and `Ctrl+g` for the local `$EDITOR`. `@` completion searches the TUI launch folder and inserts an absolute path reference as text: it does not attach or read file contents, grant a workspace, or ensure that another environment can reach the path. Esc returns to Normal, then backs out with the draft retained; in Normal mode `Space c s` stashes or restores that prompt together with its files and project choices in this TUI.

To start with files, drop them on the **New project** Insert draft or paste a clipboard image there. Check the destination before releasing: the files are copied to [Demi’s host cache](docs/guide.md#terminal-features) now, not sent to General. Press Enter with or without a caption to create the lead. Reviewing the draft alone never starts a project.

Before sending, choose each launch field independently. Type `/model` or `/thinking` and press `Enter`, or use `Space c m` / `Space c t` in Normal mode; picking a value only changes this draft. `Inherit` is the default for each field. The compact model picker shows configured/default hints and daemon-recorded observations, not a live Pi catalog or availability promise; an exact custom `provider/model` is an unverified request. Thinking offers Pi's launch levels (`off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`), not levels verified for the selected model. Inherited model uses the director's configured model; otherwise it uses a valid reported model if the director is running, then the daemon default. Inherited thinking uses the director's configured value, otherwise the daemon default. If no value is configured, Pi applies its own default. Demi checks an explicitly requested model against the actual new writer before sending the opening prompt. If the writer does not report that exact model, the lead may already exist but the prompt is held—there is no fallback to Inherit or automatic second project. Explicit thinking may be clamped by Pi and is not correlated-verified. Options never change the director's settings. If support disappears after a choice is saved, Demi keeps the choice and prompt draft, blocks sending rather than silently falling back, and lets you clear the field with `Inherit` in its picker. Explicit choices may be unavailable with an older daemon or an incompatible configured Pi launcher. The draft-local slash actions are limited to `/model`, `/thinking`, `/repo`, `/mcp` and `/help`; live-session commands, dynamic/native catalogs and shell are unavailable. A one-component leading-slash token such as `/tmp` is reserved or ambiguous, not a safe path prompt; use prose, `@path`, or a slash-delimited absolute path such as `/tmp/repo`. Demi preserves the opening text it submits, but Pi startup hooks and runtime behavior still apply; this is not a sandbox.

Use `/repo` then Enter in New project to choose an **implementation source** without putting its path in the prompt. Click the **Repository** row or use `Space c r` in Normal mode to open the same picker over an existing draft. Choose the exact root of an external JJ checkout; `@` path completion can reach absolute paths outside the launch folder, including paths with spaces. In this field, Enter fills a suggested folder and a separate Enter chooses the filled path locally. If the exact folder already ends in `/`, Enter chooses it unless you’ve selected a child. Tab continues into a folder; Space after a quoted folder completion steps outside its closing quote. Spaces after an `@` reference or closing quote are separators. A plain path keeps its trailing spaces; use quotes for intentional spaces at the edges of a reference, or to select a directory literally named `clear` with inline `/repo`. Esc cancels without changing the selection; `Ctrl+x` in the picker clears it to leave the project unbound. The draft shows the chosen source before you send. If that target cannot be verified or the daemon cannot bind it, Demi leaves the draft and choice intact rather than starting an unbound project.

Use `/mcp` or `Space c p` to choose the lead's initial MCP servers without changing General. This is an [offline launch choice](docs/guide.md#owner-led-projects), not the director's live panel. Pick a repository first to include its definitions. Only explicitly chosen repository servers can run on the private lead; choosing a source alone does not enable them. Leave MCP at its default to keep ordinary launch behavior. Before choosing servers or explicitly disabling all of them, check the [Pi extension and tool allowlist](docs/guide.md#project-mcp-requirements).

**New project** starts one owner-held lead with a private working directory and no JJ workspace. It is an ordinary project lead: it can use the regular worker tools, message its parent when project handling permits it, coordinate descendants, and attach to its own Pi session. `r` on the Desk's project row or `Space p r` in Overview renames a project started this way. Ordinary tool settings, explicit denials, and tree permissions still apply.

For work needing an isolated checkout, the lead uses ordinary dispatch with the intended JJ source and a scoped task brief. If `/repo` was selected, a dispatch from outside a managed checkout must use that exact external root; a descendant already in a managed checkout can use its own verified workspace in the same store. The source is shown separately from any granted workspace. Selecting it does not allocate a workspace, change the lead's working directory, grant project trust, or authorize implementation. Shared dispatch without a registered parent workspace does not inherit one. A failed placement does not fall back to another checkout. If the reply is lost, check the exact project/worker before retrying. The private state directory must be outside Git and JJ repositories.

Overview puts the lead chat and its exact direct workers in one list, whether or not the lead has a workspace. It keeps each worker's real status, workspace/context location and activity separate from the project conversation; exact IDs distinguish duplicate or clipped display names. Deeper descendants remain in the Desk tree. Press `Enter` on the intended worker row to open that actual chat; from there, use `Space p w`, `Space p e` or `Space p a` for that worker's workspace, review or artifact subtree. Highlighting a row alone does not retarget a command, and Demi never chooses a child for you. Inbox requests, handler, activity, draft, held recovery and the real originating-TUI First prompt receipt remain separate; the prompt copy is read-only, and no inferred “Implementer” row is shown. **Hand back** (`Space p h`) immediately returns project handling to the director without a note, decision disclosure or director prompt; it does not switch chats or replace the lead's conversation. This is coordination, not an OS sandbox; agents run with the owner's authority.

General, lead and worker chats use the same editor and command picker. Session actions such as `/model`, `/thinking`, `/compact` and [`/mcp`](docs/guide.md#native-extension-panels) address that chat's writer without changing who handles the project. Only General can start a fresh conversation with `/new`. A **New project** draft has no writer and keeps its own local launch choices.

In a chat or **New project**, open `/thinking` or `/model` with Enter, then type or paste to filter immediately. Use ↑/↓ to move, Backspace to edit, Enter to choose or Esc to cancel. For example, type `xh` to find `xhigh` when offered. In a live chat, `Space c t` still cycles levels rather than opening the picker.

A successful **project-creation receipt** proves that the lead was created, not that its original prompt reached the lead. Check the actual lead chat and held input before sending anything again; a local **First prompt** copy is read-only, not a delivery receipt. If creation is unconfirmed, only the originating TUI can check its exact opaque Operation ID, while it still holds the attempt; the status query never resubmits. After quitting, the local check is gone and there is no typed-ID lookup. A created lead appears in the Desk on restart; a missing status or row is not proof of refusal.

If a lead's opening is held, **Resume can send it**. To replace it instead, use `Alt+↑` when recovery is offered. Recovery sends nothing. Ordinary text returns to the lead’s draft, but an opening with files yields only a read-only text receipt, not the files. If the reply is lost, use **Check held recovery** in Overview rather than trying again. Confirm recovery before composing a replacement and re-attaching files. See [queued and held openings](docs/guide.md#owner-led-projects).

### Project Desk work status

Desk work cues describe current lifecycle, branch or input state separately from the latest settled turn. Inbox requests and Updates reports are separate signals. **Report missing** means the lead's last eligible run did not yield a verified completion report; it is not a report and does not prove whether the work itself succeeded. **Report blocked** records a valid blocked outcome, not completion. A historical **Last turn** label is not proof of prompt delivery, readiness, landing, integration or safe deletion; selecting a row may show the exact turn and state separately. A workspace cue is only a last sample and explicitly says integration is unchecked.

### Three separate signals

- **Updates** (`Space u`) shows the latest unacknowledged, verified `Outcome: complete` report for each project. A report must include a nonblank body after its exact first line; ordinary replies, chat outcomes, blocked outcomes and missing or unverifiable reports do not count. The badge counts reports, not projects or messages. A confirmed message or steer in a lead’s chat acknowledges that project’s earlier reports, not new arrivals. General and worker chats don’t clear Updates. Open a report to its visible detail; `a` acknowledges only that exact detail and advances. `l Lead & ack` or clicking the available **Lead & ack** opens that exact chat and acknowledges only after navigation succeeds. If the detail is loading, unavailable or already covered, `l Lead` navigates without acknowledgment. Frozen detail keeps its original Turn N; it never substitutes a newer report. There is no bulk acknowledgment; a report checkpoint is not chat-read state or delivery receipt. General project-result links open the exact lead chat without acknowledging the report. The verified outcome line is hidden in the lead’s Quiet chat and report excerpts but remains in All/raw.
- **Inbox** (`Space i`) holds open questions, decisions and blocked handoffs. ↑/↓ selects and Enter opens the exact form; follow its own answer controls. Esc backs out without submitting. If the request closes, an open form cannot answer the next one by accident. When available, `r` on the list opens TUI-local saved answer text left behind by a closed request; `y` copies it. This is not a history of submitted answers.
- **Blocked handoff** means a project lead finished a turn but still needs help. Check the lead, turn and current handler. `o` opens the lead without clearing the item; `r` starts a separate reply, **a new message to the lead**, not an answer or takeover. `d`, then Enter, dismisses only this item without sending anything. Neither reading it nor switching projects resolves it. [When a blocked report reaches Inbox](docs/guide.md#project-reports).
- **Issues** (`Space l`) holds local diagnostics, notices cut short in the banner, and **Check** reminders for unconfirmed operations. Dismissing one doesn't check, undo or retry anything. Connection status is separate.

**Quiet** keeps the routine tool and thinking output out of chat. In General, compact project progress relies on verified sources; mixed or unverified conversation remains visible. `Space v` switches to **All** for the source transcript in order. Use `,` / `.` to move the previous or next selectable block heading to the top of the transcript pane, including short final links; alignment follows reflow and older pages. Manual scrolling and `Space c l` (**Jump to latest**) stay separate. Enter collapses or expands a block, or click its arrow: `▾` is expanded and `▸` is collapsed. If the selected reply heading is underlined, Enter checks its fold state first. A second deliberate action changes the fold after confirmation. Browsing and folding never acknowledge Updates. Use `i` to write.

In the transcript, matching colors help you follow a sender across messages
and results. Colors repeat. Check the name in the heading and use
`demi agent ls --json` to look up exact agent IDs.

When an agent reads an image, Quiet shows a compact result with the path and image size. Select it and press Enter, or click its heading, to preview it. All shows a small thumbnail while the read is collapsed; expand it to see the result details. Without terminal graphics, both views use an image label instead.

Use **Space** for commands and **`?`** for keys in the current view. Type the chord one key at a time; Esc cancels. In Insert, Space and `?` are text: leave typing first. `Space c n` opens the current recent notice only while it is still available. In Normal mode, `Space c s` immediately stashes the current draft or restores its stash into an empty composer. Remove attachments first in chat; a New project stash keeps its files. It never sends and never overwrites either draft. `Alt+Shift+S` and `Alt+Ctrl+S` still work in the composer. Stashes are local to the TUI and the exact conversation. See the [shortcut migration and CLI recovery map](docs/guide.md#find-an-action), [config](docs/guide.md#configuration-and-state), and [build storage](docs/guide.md#build-output-and-cache). Demi [is not a sandbox](docs/architecture.md#trust-boundary).

In **Issue details** (`Space l`), the highlighted reminder is already open. `Tab` and `Shift+Tab` cycle the list; scroll or drag to select text in the diagnostic. `y` sends the full diagnostic to the clipboard without display wrapping. “Body copied” means the terminal confirmed that copy; an unconfirmed copy is not retried. `e` opens safe summaries of the remaining reminders in `$EDITOR`. `d` dismisses just the highlighted reminder and opens its successor at the top; `u` undoes the last dismissal while the reader is open. The live connection warning is separate, even after dismissing the last reminder. On terminals that don't report key releases, pause for a second after `d` before tapping again. `Esc` returns to where you were.

[Operator guide](docs/guide.md) · [Terminal features](docs/guide.md#terminal-features) · [Architecture](docs/architecture.md) · [Agent interface reference](docs/agent-interface.md) · [Cut a release](docs/guide.md#cut-a-release) · [Project Desk design reference](docs/project-desk/README.md) · [Ideas](docs/ideas/README.md) · [Contributing](AGENTS.md)
