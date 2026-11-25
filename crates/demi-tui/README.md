# demi-tui

`demi-tui` is the terminal frontend only. It depends on `demi-protocol`,
`demi-render`, and owns its private Helix-behaviour editor; the embedding `demi` crate supplies daemon
RPC and host actions. `HostAction::Attach(AgentId)` is a
protocol-neutral callback: the host returns an `ActionJob`, and the `demi`
crate runs the ticket 12 attach flow in it (`crates/demi/src/attach.rs`).
`with_terminal_suspended` is the public helper for host commands that need the
foreground terminal.

## Attach (`space a`)

The job runs on its own thread and daemon connection, never on the RPC
worker, so the tree, transcript, inbox and Ctrl+C keep working while
`attach.begin` waits for a busy turn. The status line reads `attach: waiting
for <agent>'s turn to settle — ctrl+c interrupts it`; Ctrl+C sends the daemon
interrupt (the same Pi sequence as `demi attach --force`), which ends the wait.
Once the lease is ready the TUI suspends the terminal, runs the attach command,
then shows the `attach.end` outcome the CLI prints (`lease retained … Ctrl-\`
only after a detach; after quitting Pi, that Demi is resuming the agent). Only one attach runs at a time. `q` still quits at once
while an attach waits; the persisted lease intent stays `releasing`, and the
TUI prints after exit what happens next and that `demi attach <agent>` reaches
the same lease (see `crates/demi-daemon/ATTACH.md`).

## Lifecycle keys (ticket 21)

From the tree or transcript pane, `space s` parks the selected agent,
`space x` kills it after a `y` confirmation (any other key cancels), `space R`
resumes it, and `space ctrl+r` resumes interrupted agents and agents stopped
by a rate limit (directors first, then workers by most recent activity;
`resume_all_order`, shared with `demi resume --all`). They call the daemon's
`agents.stop`/`agents.resume`, one at a time like other mutations, and are
never retried or run automatically. The status line reports the outcome:
`Parked w1`, `Killed w1`, `Resumed w1`, a daemon refusal (`Resume w1 refused:
the agent is running`), a stop that changed nothing (`Park w1 changed nothing:
it is attached`), or how many of a Resume all were refused and why.

## Current behavior and boundaries

- Default `demi` and explicit `demi tui` open the UI. `q` quits only the UI.
- The app subscribes before fetching the agent rows and inbox once. The focused
  transcript hydrates from its newest 200-entry page once on start, focus change,
  and reconnect, then applies pushed protocol events. There are no periodic
  list, inbox, or transcript RPCs. A separate bounded reader feeds the UI;
  daemon calls run on the host worker, never the terminal thread. The terminal
  checks input every 35 ms but draws only when state changes.
- On reconnect, the subscription resumes from the focused transcript's last
  `(launch,seq,idx)` cursor. Events received during hydration wait for the page,
  then dedupe against its boundary; unfocused agents update only rows/inbox.
  demid replays old cursors from retained logs when the ring cannot cover them.
  `lagged` ends the subscription and causes an immediate reconnect; `resync`
  refreshes a page whose event history is unavailable. Missing/expired launch
  logs are named in the status line. Mutating RPCs are never retried.
- Scroll above the top of a loaded page (`k`, Up, PageUp, or mouse wheel) to
  prepend the preceding page, keeping the viewport and expansion state. Focus
  changes and reconnects reset to the newest page. Paging runs on the worker;
  finished-launch query cost still grows with the size of a launch reduced
  (DESIGN §5), and an in-flight page can delay other worker RPCs.
- One blank row parts prose (messages, replies) from each run of tool,
  thinking and mail rows, which sit two columns in; there are no other separator
  rows. Thinking appears as a one-line expandable row alongside tools, and so
  does mail (a
  user turn made only of pushed results, agent messages or requests); Enter
  or a click expands any of them. `,`/`.` move between expandable rows. Tree rows show live
  activity (or lifecycle when not live), context percentage and cost when
  available, open-question count, and naturally sorted names. A new open
  question emits terminal BEL once (not suppressed for the selected agent);
  questions present at startup do not ring.
- Transcript and tree styling leave the terminal background at its default.
  Code highlighting uses ANSI palette colors rather than fixed RGB.
  Deterministic `TestBackend` regressions check worker and director screens
  for no explicit backgrounds or RGB foregrounds; they do not prove contrast with every custom palette or
  stand in for the real-Mac/light-terminal dogfood check. Desktop notifications
  and kitty title badges are not implemented.
- The input is the private Helix-behaviour `demi-tui::editor`. Bracketed paste is literal
  (never dispatched as keys, never sent) and, as in Helix, normalizes line
  endings to LF. Enter sends with `auto`,
  Alt+Enter queues a follow-up. Ctrl+C invokes the current daemon interrupt,
  which cancels open Pi dialogs and clears the Pi queue before aborting; the
  cleared messages come back appended to the input box, never lost.
- The inbox handles ACP's simple single-select string enum, boolean confirm,
  string input/editor, and permission-option forms. Arbitrary multi-property
  forms and multi-select questions are not implemented in this M1 surface.
- Shell/workspace operations, dispatch forms, command palette, keymap
  configuration, desktop notifications and kitty title badges,
  queue-cancel-via-second-Ctrl+C, and automatic director creation remain deferred.
  M2-10 capacity admission is in the daemon: the tree shows `queued`, and Resume
  all queues excess requests without bypassing global or per-repo limits.
  `?` opens the in-product help overlay outside the input; a floating which-key
  pane lists leader actions while the space prefix is pending. The footer shows
  `q quit` only while the agents pane is focused and never names the active pane.
- `$EDITOR` is parsed as an argv command and run as a child while the terminal
  is suspended. Clipboard yanks are sent over OSC 52 and also set through `arboard`;
  failures are shown only when both fail.
  Terminal state (raw mode, alternate screen, mouse capture, and kitty keyboard
  flags) is restored on normal exit, external-command returns, and panic paths.

## Syntax warming and grammar scope

The UI starts a background thread that loads two-face's syntax set and exercises
Rust, TypeScript, Python, and Bash highlighting. The measured first-use timings
in the S5b prototype for the pure-Rust `fancy` engine were 31.75 ms (Rust),
286.81 ms (TypeScript), 42.88 ms (Python), and 44.17 ms (shell). These are
single-process grammar-use measurements, not end-to-end TUI first-paint
budgets; no first-paint budget is claimed here. The prototype found two-face
exclusions including PowerShell, Sass, ARM Assembly, and Babel JavaScript.
Unknown/unavailable grammars render as plain text. See `docs/REFERENCE.md`,
S5b, for the measurement method and caveats.

## Performance evidence

Ticket 16's bounded Linux release measurements and commands are in
[`PUSH-EVIDENCE.md`](PUSH-EVIDENCE.md). Idle CPU is independent of the loaded
transcript length in those samples; ticket 24's first-paint and sustained-streaming
measurements (old test peer, Linux only) are in its historical protocol-3 budget
section, including cold-start and streaming-stall outliers. The benchmark is
archived; the figures are not evidence for the current build. No real-provider,
real-zmx, or macOS result is claimed.

The M1 surface deliberately does not implement directors, a notifications
engine, automatic parking, or broader M2 orchestration.
