# Offline system tests

`cargo test --workspace --locked` runs the system journeys alongside the crate
tests, Node bridge and schema checks, then doctests. No runner or thread override
is needed. The native `system` target compiles the shared process, socket and PTY
drivers once; each case still creates its own fixtures. Tests must not depend on
execution order or reuse another case's process, paths, repo or database.

For an old `demi-it` target, use its name as a module prefix. For example:

```sh
cargo test -p demi-it --locked --test system -- --list
cargo test -p demi-it --locked --test system -- daemon::push_cases::
cargo test -p demi-it --locked --test system -- project_conversations::comma_finds_the_previous_reply_through_multiple_quiet_history_pages --exact
```

The external daemon workspace cases now use `jj::` here, the TUI clipboard
subprocess pair uses `transcript_selection::`, and the renderer graphics cases
run with the other renderer tests (`cargo test -p demi-render --lib -- tests::graphics::`).
The browser cases remain opt-in; supply a local headless Chromium executable
via `DEMI_TEST_CHROMIUM` and run `--test system -- artifacts::annotation_ --ignored --test-threads=1`.
This includes real same-tab reloads across fixture republishes of Markdown and HTML.

Only the multicall fixture opts non-graphics PTYs out of speculative grammar
compilation. They still run the real highlighter on use. Graphics journeys
exercise normal eager startup. `start_with_checks` checks the real queue and
idle probe more often (100 ms) and advances only the settled-push evaluator's
monotonic input (20×). Negative push checks in those journeys wait for periodic
sweeps with finished publication tasks, not five seconds of wall-clock silence.
Owner input age, I/O deadlines and park thresholds remain real. Use normal
startup to witness default scheduler behavior, as in the deep delegation/claim
and owner PTY hangup tests. The latter keeps a real five-second quiet window.
