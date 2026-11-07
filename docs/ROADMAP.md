# Roadmap

What is built, what is next, and the backlog. Behaviour is specified in [DESIGN.md](DESIGN.md); current state and evidence in [STATUS.md](../STATUS.md); out of scope in [SCOPE.md](SCOPE.md); open owner questions in [OPEN-QUESTIONS.md](OPEN-QUESTIONS.md). Each milestone ends in something the owner can dogfood. Per-ticket briefs, review reports and evidence for M1–M3 are in jj history (the M1/M2/M3 ticket files and PI-UX-GAPS were folded in here on 2026-11-05 in jj change `pplnkzzl`; read them with `jj file show -r pplnkzzl- docs/M2.md`).

## Done

**M0 · Spikes.** [REFERENCE › Spike findings](REFERENCE.md#spike-findings).

**M1 · Pi core, human-driven** (passed the owner's Linux dogfood 2026-10-30, Pi 1.4.0, zmx 0.8.1). Shim, demid (registry, push, park/resume, restart reconcile, history, retention), the Pi adapter, jj workspaces (create, diff, forget), the CLI, TUI v1 and the zmx attach lease. Sleep/wake and kitty graphics after reattach were not run.

**M2 · Directors** (built 2026-10-31 to 11-03; the M2-14 owner run passed steps 1–7 and 9 on 2026-11-01). The embedded `demi-bridge` Pi extension with native `dispatch`/`send`/`agents`/`stop`/`remove`/`wait`/`result`/`inbox`/`answer` tools; caller identity, attribution and reach; persisted results pushed to parents; question routing to parents with the owner's inbox; one global director with `director new`; launch loadouts (model, thinking, tools, MCP, workspace; profiles were built and then removed); capacity limits with a durable FIFO; idle auto-park; desktop/bell/kitty notifications; rate-limit stop; slash commands, `/model`, `/thinking` and `/compact` from Demi's input; extension status lines and widgets; Pi-style queued messages with alt+↑. **Exit** (the owner adopts the director workflow for daily work) is the owner's call: see Q45.

**Dogfood batch (2026-11-04/05)**, from the owner driving a director and workers on Demi itself: agent messages wrapped as `<agent-message>`, agent reach rules, a waiting parent frees its slot, held sends to queued agents, live-reloaded limits, worker role prompt, director `remove`, per-workspace `DEMI_CACHE_DIR` with `[launch.env]` templates, workers' children join the parent's workspace, `[director] exclude_tools`, and TUI work (narrow stacked layout, inbox as a pane, frameless transcript, compact header, tool-row and thinking styling, leader timeout, Backspace over SSH).

**Images and Mermaid diagrams** (built 2026-11-07, display only; moved out of Later): kitty graphics detection that fails closed, Pi image blocks in tool results and user messages, and complete Mermaid blocks as images, drawn with kitty Unicode placeholders; text and ASCII fallbacks otherwise (DESIGN §12). Live terminal behaviour is an owner check (STATUS).

## M3 · Review (in progress)

Make reviewing and landing agent work comfortable from Demi. Conflict surfacing moved to Later (owner).

| Ticket | State |
|---|---|
| M3-01 `@` file completion in the input (DESIGN §12) | built, reviewed; owner try-out pending |
| M3-02 stale workspaces updated before the next turn (DESIGN §9) | built, reviewed and re-reviewed; owner try-out pending |
| M3-03 workspaces named `demi-<agent>` (DESIGN §9) | built, reviewed and re-reviewed; in daily use |
| Hunk integration (review an agent's diff in hunk) | not started |
| kitty `space A`: attach in a new kitty tab (DESIGN §12 Attach gestures) | not started |
| `space t` / `space e`: shell or `$EDITOR` in the agent's workspace | not started |

## Backlog (unscheduled; owner to pick)

- **TUI leader actions**: `w` workspace diff/forget, `c` compact, `m` model; `gd`/`gp`/`gi`/`gw` chords outside the input.
- **Config files**: one TOML keymap, Demi's theme file with optional Pi theme import.
- **Clipboard**: OSC 52 copy (arboard can lose the clipboard on Linux without a manager).
- **Smaller Pi-UX items**: JSONL export, extension `set_editor_text` prefill, jump between prompts. Unverified: terminal text selection while Demi captures the mouse.
- **Engineering debt**: tests that send and then wait for an idle row can pass early: a send returns at Pi's receipt and the row stays idle until `agent_start` (STATUS › Known limits; Q46). An attached-restart test's reported ConnectionReset is still unexplained (STATUS › Validation).

What Demi won't do is in [SCOPE](SCOPE.md).

## M4 · Claude Code

The Claude adapter (codec, driver, fixtures in `fixtures/claude/`), the permission and questionnaire inbox, `demi mcp` (stdio MCP server) for Claude directors, the rate-limit meter, per-account capacity, mixed-harness dispatch. Residual headless facts to record first: DESIGN §14 gap 17 (pre-authorized on S4 terms).

## M5 · Remote hosts

Right after M4 (owner). Each machine keeps its own daemon and state; the local TUI and CLI reach a remote demid over SSH; `AgentRow` gains `host`. Design to be written before M5.

## Later

The ACP adapter once the owner uses an ACP agent (owner); conflict surfacing; transcript search; budgets (spawn `limits`); a session-file fallback for expired launch logs; phone push (owner).

## Owner checks outside milestones

- **Real-Mac check** (owner): whenever the Mac is available; checklist in [DOGFOOD.md](DOGFOOD.md#real-mac-check).
- **Unrun live checks**: desktop notification (M2-14 step 8); sleep/wake with a busy agent; images and Mermaid in kitty, across attach, inside zmx and over SSH (STATUS › Owner next).
