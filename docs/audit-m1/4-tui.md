# Audit 4: TUI, editor and rendering

**Method.** I read DESIGN §1–2, §5, §6 (Interrupt), §12, M1 tickets 09–11, Q9/Q24/Q25/Q32/Q33 and Defaults N/O/V/Y. I also read all of `demi-render`, `demi-tui`, the editor's key layer, the TUI host (`crates/demi/src/lib.rs:159–234`) and `demi-it/tests/tui.rs`. I ran the TUI in a PTY against demi-fake in a throwaway HOME (screen dumps, 130×36 and 80×24) and measured polling on a release build. The render, editor, TUI and PTY suites pass (173 tests). One transparency note: a scratch script ran `demi-it daemon stop` once without the throwaway env. It found no daemon at `/tmp/demi-1000` and created nothing in the owner's real state.

## 1. Verdict

The renderer held up well. Every tool collapses to one row, Enter or a click expands it, edits show highlighted diffs, and all of it comes from pinned crates in about 1.3k lines, which is on S5b's estimate. The editor follows Helix closely wherever it implements a command. The TUI shell is where the design slipped. It polls full transcript snapshots instead of §5's snapshot-then-subscribe, which costs 43–70% of a CPU core while idle on a long transcript. And it under-delivers on "watch many agents": the tree row has no context, cost or current activity.

## 2. Deviations

1. **(high) Polling instead of push.**
   - Docs: §5 "Snapshot then subscribe" and §12 Performance ("other agents update only their tree row, throttled to 4 Hz"). demid already serves `events.subscribe` with cursors (`server.rs:131,162–217`).
   - Code: every 250 ms the TUI calls `agents.list`, `requests.list` and the whole `transcript.get` (`app.rs:29,354,406–411`; `lib.rs:194–209`). It stores the cursor and never uses it (`app.rs:462`).
   - Measured (release build, idle, agent focused):

     | Transcript | Reply size | TUI CPU |
     |---|---|---|
     | 2 entries | small | 0.2% |
     | 52 entries | 427 KiB | 5.4% |
     | 202 entries | 1.7 MiB | 42.9% |
     | 402 entries | 3.4 MiB | 70.5% (110 MB RSS) |

     demid itself stays at 2% or less.
   - Worse. The code should change. README and STATUS disclose the polling but not its cost.
2. **(medium) Interrupt silently drops queued messages.**
   - Docs: DESIGN:385 and Default V say the texts Pi clears go back into the input box.
   - Code: the codec drops `queue_update`, with the comment "the driver reads the queue from clear_queue" (`codec.rs:484–489`), but no driver does. `agents.interrupt` returns `{}` (`server.rs:301–305`).
   - So a steer or follow-up that was queued, and never visible anywhere, vanishes on Ctrl+C. Worse; the code should change.
3. **(medium) The tree row is thin.**
   - Docs: §2 Watch, the screen sketch, and Q9 / DESIGN:676 ("Cost is always shown (tree…)").
   - Code: a row shows only the name, a status glyph, the lifecycle and `?N` (`app.rs:1245–1275`). Context and cost appear only in the focused agent's header.
   - Idle agents read "running" (verified: `impl ○ running` while its header says `idle`).
   - `last_activity` and `diffstat` are always `None` (`registry.rs:550–551`). The header's `thinking —` is a literal (`app.rs:1369`), and the model comes only from the spawn spec.
   - `demi ls` shows more than the TUI does. The code should change.
4. **(medium) Keymap.**
   - `g` alone jumps to the director instead of starting the `gd`/`gp`/`gi`/`gw` chords (`app.rs:620`).
   - A bare `r` opens the inbox (`577`).
   - The leader has only `a`, `r`, `?` and a `d` stub (`585–607`).
   - Help is one status line, cut off at 80 columns (verified).
   - The footer shows "q quit" in focuses where `q` does nothing (`577,1140`).
   - There is no TOML keymap (Default N).
   - Neutral for M1, but help needs an overlay.
5. **(low) Editor: Demi additions that aren't Helix.**
   - `/` inserts a slash rather than starting a Helix search. `0` and `$` are vim-style aliases. Enter submits. The input starts in Insert.
   - All are documented in DIVERGENCES.md under "Intentional input-box boundary" and are reasonable, but the owner asked for "only helix behaviors" (6.4).
6. **(low) Ticket 11's acceptance named expectrl; the tests use Python's pty module.**
   - Seven of the eight PTY tests talk to a Python fake socket; only one uses the real demid (`tui.rs:115–396,428`). Neutral.

## 3. Gaps

1. **(medium) No performance budgets.**
   - §12 says "M1 must set end-to-end budgets". None exist, and STATUS admits it. 2.1 shows why they matter.
2. **(medium) Ticket 09's acceptance claim is overstated.**
   - "Regressions pass on ACP input": `regression.rs:1` uses `demi_render::model`, not ACP.
   - The ACP path is covered only by the five Pi fixtures, which contain only `bash` and `ask_user_question` tools and no thinking.
   - So read, edit, write and grep rows, and edit diffs, are never tested from real Pi records.
3. **(medium) No notifications of any kind.**
   - Ticket 06 deferred desktop notifications to ticket 11, which shipped no bell, badge or desktop notification.
   - An open question shows only as `?1` in the tree. The waiting agent's transcript shows `ask_user_question ◐ → …` without the question text (verified).
4. **(low) `StreamingMarkdown` is used only by tests.**
   - Streaming re-renders the whole message on each 250 ms poll, so text updates at no more than 4 fps.
5. **(low) Missing TUI controls.**
   - There is no workspace-diff overlay, spawn form, command palette or help overlay.
   - The TUI can't stop, park or resume an agent, although §2's Control row lists stop for M1 and §4 offers Resume "from the TUI/CLI".
   - Without `agents.remove`, the tree grows forever. It sorts by name as a string (`app.rs:1027`), so `w10` comes before `w2`.
6. **(low) Yank is fragile on Linux.**
   - §12 says "OSC 52 or arboard", but only arboard is used, and the `Clipboard` is dropped right after `set_text` (`app.rs:695,935`).
   - arboard's own docs warn that the contents may then be lost on Linux unless a clipboard manager is running.

## 4. Design stress

1. **(medium–high) The palette is hard-coded dark.**
   - User rows paint `Rgb(52,53,65)` behind the terminal's default foreground (`view.rs:236`). Diff tints are dark (`diff.rs:8–9`), and syntax uses Base16OceanDark (`highlight.rs:157`).
   - Default O names rose-pine-dawn, a light theme.
   - Inference, not tested: on a light terminal, user messages would be dark text on dark grey. Putting off the theme file turns this into a day-one problem.
2. **(medium) Density is lost outside the tool rows.**
   - A blank line separates every item that isn't a tool (`view.rs:371–374`), and thinking is its own "Thinking…" item (`255–257`).
   - A step of [thinking, text, tool, tool] takes about 6 rows for 2 tools. "Ultra dense" now depends on prose and thinking, not on tool rows.
   - How often this happens with real Pi is inferred, since the fixtures have no thinking.
3. **(low) Smaller rendering bugs.**
   - Expanding a tool while the view follows the tail scrolls that tool's own header off screen (`app.rs:1403–1407`; verified with a 60-line bash output).
   - Diff line numbers count from the start of each Pi edit snippet, not the file (`codec.rs:1002–1009`, `diff.rs:48–53`), so every edit starts at line 1.
   - The summary counts only the first edit in a call (`tool.rs:26–27`).
4. **(low) Push isn't trusted yet.**
   - The README justifies full snapshots as a way to avoid missed chunks. Subscribe replays only from demid's in-memory ring (ticket 06 follow-up), and the TUI doesn't trust it.
   - The shim-log fallback the design assumes (§5) has to exist before push can replace polling.

## 5. Spirit

- **Renderer: on-spirit.** One-line tools, click or Enter to expand, highlighted diffs, and a 40-row cap with "attach for full output" (`tool.rs:9,110`) match "1 line summaries… attach for details… clicking… seeing diffs" exactly. It shows restraint, not scope creep.
- **Editor: faithful.** Each Helix behaviour is cited to its source. The command set equals the owner's Pi extension, but core Helix keys (`f`, `t`, `A`, `I`, `p`) fall through and do nothing.
- **TUI: a single-agent viewer with a list.** It is not yet the "one terminal to direct many coding agents" of §2. To see what an agent is doing, what it costs or how full its context is, you must select it. You can't dispatch, park, resume or review a workspace diff from it. M1 put dispatch in the CLI, so this is partly planned. But the idle CPU (fans and battery on the Mac run) and the "running" label on idle agents would surprise the owner.

## 6. Discussion points for the owner

1. **Polling cost.** Before dogfooding, skip `transcript.get` while the agent's cursor hasn't moved (a cheap fix), and move to subscribe once the shim-log replay exists.
2. **Theme.** Ship a minimal light/dark choice, or use only the terminal's default colours, before the run. The full theme file can wait.
3. **Tree row.** Show the status word or current tool, context %, cost and `?N` on each row, and drop "running".
4. **"Only Helix" in the editor.** Keep `/` for slash commands, confirming the trade against Helix search; drop the `0`/`$` aliases; decide whether `f`, `t`, `A`, `I` and `p` belong in M1.
5. **Queued messages.** Implement the designed restore of the cleared queue, and show queued messages, before the run. A message lost silently is the worst kind of failure.
6. **Density.** Fold "Thinking…" into a marker and drop the blank lines between prose and tool rows.

## 7. Doc-only fixes

1. DESIGN §5 and §12 should state that the M1 TUI polls full snapshots at 4 Hz and never subscribes.
2. STATUS, ticket 09: the regressions use the model types; ACP coverage is the five fixtures, with only bash and `ask_user_question`.
3. DESIGN §12: list the keys as built (bare `r`, bare `g`, and leader `a`/`r`/`?` only).
4. DESIGN §3 lists `StreamingMarkdown` as product code; note that it is used only by tests.
5. DESIGN §12 header spec, and DESIGN:676: in M1, thinking, model and diffstat show "—", and the tree shows no cost.
6. DOGFOOD step 2: `Space ?` is one status line (truncated when narrow), and `j`/`k` move between agents only when the tree has focus.
