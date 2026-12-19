---
name: experience-demi
description: Exercise a changed Demi workflow in a disposable offline environment and capture what the owner sees. Use for user-facing changes, reproducing UX bugs and checking fixes before review.
---

# Experience Demi

Work from the Demi checkout root. Read [AGENTS.md](../../../AGENTS.md) and
[UX guidance](../../../docs/UX.md). State the owner's goal and the visible
outcome that would prove it. Pick one realistic starting state, including a
competing target or long content if it could expose a mistake.

## Run the journey

Use the checkout's pinned toolchain and [per-workspace target](../../../docs/guide.md#build-output-and-cache).
Find the nearest [offline system test](../../../crates/demi-it/README.md).
For example, from the root with dependencies provisioned:

```sh
cargo test --offline --locked -p demi-it --test system -- --list
cargo test --offline --locked -p demi-it --test system -- \
  project_conversations::updates_acknowledges_one_visible_item_and_advances_through_exact_excerpts \
  --exact --nocapture
```

Confirm the named test actually ran. This [Updates journey](../../../crates/demi-it/tests/system/project_conversations.rs)
starts three leads, opens Updates with Space u, acknowledges Comet and checks
that Beacon is selected. The CLI, daemon and TUI are real. Pi replies are
scripted. Pick a different test for a different workflow.

- Reuse [World](../../../crates/demi-it/tests/common/mod.rs) and
  [TuiPty](../../../crates/demi-it/tests/common/pty.rs) for missing coverage.
  Drive keys and wait for a visible condition, then verify the resulting state.
  Include a relevant cancel, return, or retry path. Exercise CLI-only changes
  through the disposable CLI and check output, exit status and side effects.
- For layout, run the same journey at the relevant [sizes](../../../docs/UX.md).
  `TuiPty::spawn` takes **rows, then columns**. A normal pass prints no
  screenshots. For a diagnostic capture, temporarily add
  `eprintln!("{}", tui.screen());` after a settled wait in the test and run
  with `--nocapture`. Remove just your diagnostic edits. Keep useful regression
  assertions. Screen text loses styling, so inspect cells for style claims.
- For exploratory use with Pi's `tui-control`, first verify an offline launch
  command with disposable HOME, XDG paths, runtime, cwd and scripted peers.
  Use `tui_open` with that command, `tui_read` with `until` for visible text,
  `tui_send` for input, then read again (`ansi: true` for styling). Close
  with `tui_close` and clean up the disposable daemon even on failure.
  A private terminal alone does not isolate Demi. If no isolated launcher
  is available, use the system journey above. Never launch plain `demi`
  against the owner's state. Live harness calls and fixture recording
  require explicit owner authorization.

## Hand off observations

Capture the same states before and after the change when possible. Record
the revision, fixture, actual dimensions, actions, visible results and any
unobserved states. Keep sanitized excerpts outside the working copy. If
blocked, record the exact missing prerequisite and what was checked instead.
A mock-up or passing assertion alone cannot establish visual quality.
Continue with [evaluate-demi](../evaluate-demi/SKILL.md).
