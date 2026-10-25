# demi-tui

`demi-tui` is the terminal frontend only. It depends on `demi-protocol`,
`demi-render`, and `demi-editor`; the embedding `demi` crate supplies daemon
RPC and host actions. `HostAction::Attach(AgentId)` is an intentionally
protocol-neutral callback. It is not wired to the M1 ticket 12 attach lease.
`with_terminal_suspended` is the public helper for host commands that need the
foreground terminal.

## Current behavior and boundaries

- Default `demi` and explicit `demi tui` open the UI. `q` quits only the UI.
- Agent tree and focused transcript are refreshed at most four times a second.
  Every focused transcript poll fetches the daemon's complete reducer snapshot
  and cursor, rather than consuming bounded push events. Focus changes and
  connection recovery start with a fresh hydration. This avoids missing
  intermediate transcript chunks at the cost of polling and full-snapshot
  transfer; the daemon API has no transcript paging yet.
- The input is the Helix-behaviour `demi-editor`. Enter sends with `auto`,
  Alt+Enter queues a follow-up. Ctrl+C invokes the current daemon interrupt,
  which cancels open Pi dialogs and clears the Pi queue before aborting.
- The inbox handles ACP's simple single-select string enum, boolean confirm,
  string input/editor, and permission-option forms. Arbitrary multi-property
  forms and multi-select questions are not implemented in this M1 surface.
- Attach, shell/workspace operations, dispatch forms, commands, help/keymap
  configuration, notifications, queue-cancel-via-second-Ctrl+C, and M2
  directors/limits/notification behavior remain deferred. The attach gesture
  invokes only the host callback; this crate does not guess ticket 12 APIs.
- `$EDITOR` is parsed as an argv command and run as a child while the terminal
  is suspended. Clipboard yanks use `arboard`; failures are shown in the UI.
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

The M1 surface deliberately does not implement directors, a notifications
engine, automatic parking, or broader M2 orchestration.
