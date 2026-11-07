# Open questions and owner decisions

Decisions that are the owner's to make: preference, policy, authorization or scope. Engineering choices are the implementer's, and the owner can object to any of them. Reply by number ("Q45: yes"). Each decision is one line so citations elsewhere resolve; "→ §n" names the DESIGN section that states it. Original question texts are in jj history (jj change `rsxmxkny`).

## Open

- Q45 · **M2 exit.** M2 exits when you adopt the director workflow for daily work (Round 10). You have been working through a director on Demi itself since 2026-11-04. Call M2 done, or name what's missing? M2-14 step 8 (desktop notification) was never run.

## Decisions

### Round 13 (2026-11-07: backlog pruning)

- Out of scope: dispatch from the TUI (the director dispatches), git-only repos (withdraws Q15), expand-all tool rows, a global thinking toggle, a model-cycling key, and input history kept across TUI restarts → §9, §12.

### Round 12 (2026-11-05: dogfooding, continued)

- A worker may `send` to its parent and its descendants, but `stop`/`interrupt`/`wait` reach only its descendants; no agent targets itself → §5 Agent reach.
- The director should delegate only through Demi: `[director] exclude_tools` (set to `["subagent"]` in the owner's config) removes tools from director launches, and the director's tool selection is not inherited by the agents it dispatches → §10.
- Default limits `max_running` and `writers_per_repo` are 50 (2026-11-04) → §11 Limits.

### Round 11 (2026-11-04: dogfooding while changing Demi)

- An agent never lands work on its own initiative, but the owner's explicit request ("integrate it") is the permission: the director then integrates the named worker changes itself with jj (Q14/Q37 refined) → §9, director prompt.
- Alt+↑ takes back only the owner's queued messages; messages agents, the director or Demi queued stay queued, and the queue display folds them into one count line.
- No default depth limit: `[limits] max_depth` stays configurable but is unset by default (replaces Default E's 2) → §10, §11.
- A child dispatched by a worker shares its parent's workspace (joins it) unless the dispatch chooses; director- and owner-dispatched agents keep `[defaults]` → §9, §10.
- The director's base stays `@` (no change): it keeps basing isolated workers on the owner's `@`, so they see integrated mainline changes (including unlanded owner edits there); the `trunk()` default is unchanged → §9.
- Workers get a role prompt (do the task yourself, in-process subagents for short help, no status pings); the director dispatches promptly and can `remove` stopped agents → §10, §11.

### Round 10 (2026-11-03: after the M2-14 run)

- `/vibe` is let go: it was a prototype branch, never used; it is no longer an exit criterion. M2 exits when the owner adopts the director workflow → §13.
- Build Pi extension status lines/widgets (M2-16) and Pi-style queued messages with alt+up dequeue (M2-17) in M2. `!` shell commands are out of scope. Readline-style ctrl keys in the input are not wanted (the owner doesn't use Helix ctrl bindings).
- Profiles removed (owner, 2026-11-03): never requested; dispatch passes model/thinking/tools/mcp/workspace directly; the prompt body wasn't valuable. Config defaults are `[defaults]` → §10.
- M3 gains `@` file completion (a Rust crate for fast walking/fuzzy matching; `~` and `..`). Conflict surfacing and git-only repos move to Later → §13.

### Round 9 (2026-11-01: M2 recovery and final review)

- Q43 · Keep the global director exempt from `[limits] max_running`: it never queues or holds a worker slot and remains reachable when workers fill capacity. → §11.
- Q44 · Later children inherit model/thinking switches made on the director through Demi. Precedence remains explicit dispatch → parent's persisted selection → `[defaults]` config → harness default; config only fills a missing parent selection. → §6, §10.

### Round 8 (2026-10-30: after the Linux dogfood; M2 planning)

- Linux dogfood passed; the real-Mac check is **deferred**, run whenever the owner has the Mac, independent of milestones (Q42) → §13.
- Q39 · The global director runs in a dedicated directory, `~/.local/share/demi/director/`, shared mode, no workspace; it dispatches with explicit `cwd` → §11.
- Q40 · MCP: the owner uses their own `mcp` extension, not Pi's built-in MCP; keep the design, and M2-09 may open the `--mcp <names>` flag change in `~/code/pi-extensions` → §10.
- Q41 · Bridge live check authorized: one-off probes of real `pi --mode rpc --extension <bridge>` in an isolated HOME (no `~/.pi`, no credentials), never sending a prompt; results recorded in REFERENCE; not a standing test.
- Start planning M2 (done; [ROADMAP](ROADMAP.md)).
- Multi-agent `stop`/`interrupt`/`resume`/`remove`/`forget` → §5. Agent names in jj workspace names (built in M3-03) → §9.

### Round 7 (2026-10-25: pre-run scope, M1 tickets 21–25)

- TUI lifecycle controls (park, kill, resume, Resume all) built before the owner runs → §4.
- Pi RPC framing: 8 MiB record cap, oversized `agent_end` skipped → §6.
- Version warnings dropped: no untested-version warning, no shim version check (replaces Default P's warning) → §3, §5.
- Spawn `mcp`/`limits` are M2 and rejected by name until then → §10.
- Budgets measured once with the fake harness; no new machinery → §12.
- CI out of scope; the real-Mac check is the only macOS evidence → §13.
- Gap 27 resume fixture not needed; the dogfood crash-mid-dialog check covers it → §14.
- Session switch while attached out of scope (revised the same day, replacing a "new session marker" answer); the trace hook, `--extension` loading and drift detection were removed → §8.
- Transcript paused while attached is fine; live tailing dropped, not deferred → §8.

### Round 6 (2026-10-25: M1 design audit, tickets 14–20)

- A · Q38 nested base: freeze the parent (snapshot, `jj new`), base the child on `@-` → §9.
- B · Writer exclusivity: the lease plus one flock held by a `demi` exec helper; no mkdir/PID fence or `sh` wrapper → §8.
- C · Hydration via Pi `get_entries` → §6.
- D · Push now, no polling → §5.
- E · Replay only live launches; lazy history, retention, removal → §5.
- F · Pi knowledge out of the daemon → §3.
- G · Editor: keep `/` for slash commands; drop `0`/`$`; don't add `f`/`t`/`A`/`I`/`p` → §12.
- H · Density: no blank lines; thinking as a dense expandable row (a frameless paragraph-at-a-time thinking view is a possible later step) → §12.
- I · Don't over-engineer niche, unconfirmed cases (no crash-window machinery without an observed failure); also review like the user → §3, AGENTS.md.
- J · Mac and dogfood after the foundation work, not before (done; now Linux dogfood, then Mac last, Q28).
- Pre-run fixes all accepted: crash classification, restart during an attach wait, queue restore, terminal colours, tree rows, bell, lease release, workspace snapshot/forget/root guard (tickets 18–20).

### Round 5 (2026-10-24)

- Q38 · Subagent base: the spawning workspace (refined by Round 6 A), else `trunk()`; an explicit base wins → §9.
- Q15 · ~~Git-only repos: offer `jj git init --colocate` (never without a yes), else a git worktree (M3)~~ (withdrawn in Round 13: out of scope) → §9.
- Q16 · Integrations: kitty only, behind a terminal strategy → §12.
- Q18 · Remote hosts in M5, right after M4; one daemon per host → §13.
- Q19 · Never adopt sessions Demi didn't start → §2, §13.
- Q20 · ACP agents only once one is used; hide attach for agents without a TUI → §14 gap 18.
- Q21 · Keep the names `demi`, `demid` and `demi-bridge`.
- Q22 · Old jj state: forget the `mvp-*` workspaces (done; their directories were later deleted); Q22a: keep `wzoqpvnp` as the reset's base, not abandoned.
- Gaps decided: 28 rate-limit patterns (§11), 29 MCP inherit (§10), 13 bridge loading via `--extension` (§14), 14 `--mcp` flag (§10), 17 M4 live fixture recording pre-authorized on S4 terms (§14), 24 C compiler accepted (§14), 20 Claude attach with background tasks (§8). Gap 3 (Claude session drift via a `SessionStart` hook plus `claude agents --json`) is superseded by Round 7; revisit in M4 (§8).

### Rounds 3–4 (2026-10-24)

- Q35 · The director answers what it knows and escalates the rest, guided by its prompt → §11.
- Q36 · `rpiv-ask-user-question`: no upstream PR; it works as is (sequential select/input dialogs), only the UX is degraded.
- Q37 · No landing in Demi; the owner merges with jj → §9. (Refined in Round 11: the director integrates when the owner explicitly asks.)
- Q13 · Notifications: desktop + bell + kitty badge is enough (§12); phone push to be revisited later.
- Q32 · Highlighting: pure-Rust `fancy` → §1.
- Q33 · Markdown: accept `tui-markdown`, one implementation only → §1.
- Q34 · Claude trust: no setup command; prefer trust disabled, else prompt and write → §8.
- Q12 · No Demi code in extensions except `demi-bridge`; a generic `mcp` server-list flag; leave pane-control alone; no `/vibe` guard; Q11 moot → §10.
- Q10 · The director is the owner's envoy: requests go to it first, the owner has the inbox, the director gets inbox tools → §11.
- Q9 · Always show cost; rate-limited means stopped, not queued; no automatic harness switching → §11.
- Q14 · Directors may create workspaces; merging into trunk is the owner's alone → §9.
- Q17 · Claude permission mode `auto`, always → §10.

### Round 2 (2026-10-24)

- Q23 · systemd teardown risk accepted and documented; no Linux-only wrapper → §4.
- Q24 · Real Helix behaviour is authoritative for the editor → §12.
- Q25 · No vendored code; pinned crates; prefer `merman`; only markdown and diff rendering are needed; ~90% of tool calls one-line, expandable by mouse/Enter, with full detail by attaching → §1, §12.
- Q26 · Fixtures: keep the 5 Pi and 13 Claude scrubbed recordings only if paths and user are fake and no real environment values or secrets remain. The scrub check was not proof that every payload is secret-free (the Claude recordings still name claude.ai connectors and MCP servers); after that review the owner approved them for commit on 2026-10-24 (`fixtures/*/README.md`).
- Q27 · S4 leftovers (a trust entry, disposable transcripts): leave them.
- Q28 · Real-Mac run required, last, before M1 exit (replaced by Q42: deferred, independent of milestones).
- Q29 · Capacity: ≥24 GB RAM; 8 global (now 50, Round 12), 4 per Claude account, 3 writers per repo (now 50); idle workers park after 20 min → §4, §11.
- Q30 · Claude trust: convey the prompt; manual trust and a warning before attaching in untrusted dirs accepted → §8.
- Q31 · Inherited Claude plugins, user hooks and CLAUDE.md in workers are intended → §10.

### Round 1 (2026-10-23)

- Stack: Rust core, thin TS `demi-bridge`, native shim, renderer draws Demi's own items → §1.
- Q1 · Live calls authorized for S3 (Pi, Luna) and S4 (Claude, Haiku), minimal thinking, subscription billing; done. Any further live call needs explicit authorization (AGENTS.md).
- Q2 · Personal use only → §1.
- Q3 · Dirs 0700; launch logs pruned on remove or after 30 days; fixtures only from disposable repos, scrubbed → §4, §5.
- Q4 · Interrupted agents wait for Resume / Resume all, with a "continue, re-check state first" message if they were mid-turn; no OS-specific fixes such as linger → §4.
- Q5 · Base `trunk()` of the target repo; any revset per dispatch → §9.
- Q6 · zmx required; the TUI shows transcripts, tools and the inbox; full interaction via inline-suspend attach (kitty tab as the alternate); most steering through the director; no PTY preview → §8, §12.
- Q7 · macOS equally first-class; no hand-written OS-specific code → §1.

## Defaults (reviewed by the owner 2026-10-24)

All accepted as written except D, F, J and R, which the owner changed.

- A · Shims detached by fork + `setsid` only; no systemd scopes or launchd jobs → §4.
- B · Daemon auto-spawned by the first `demi`; no service units → §4.
- C · Limits queue new dispatches (rate limits stop instead); idle workers park, directors never → §4, §11.
- D (changed) · One global director; any agent may spawn subagents, whose results and requests go to that parent; a full director starts a fresh session → §11.
- E · ~~`maxDepth` 2~~ (replaced in Round 11: no default limit); in-harness subagents aren't Demi agents → §11.
- F (changed) · Central, colocated workspaces at `~/.local/share/demi/workspaces/<repo>/<id>`, configurable → §9.
- G · Build caches: opt-in env, none by default → §4, §10. Built as a per-workspace `DEMI_CACHE_DIR` plus `[launch.env]` templates (2026-11-05); the original shared-`CARGO_TARGET_DIR` example is unsafe (a `target` shared across jj workspaces gave wrong builds, REFERENCE › Crates and libraries).
- H · Read-only work runs `shared` → §9.
- I · Forget is offered, never automatic; delete only directories Demi created → §9.
- J (changed) · Worker MCP defaults to `inherit`; a dispatch selection overrides → §10.
- K · Skill scoping not in the MVP; harnesses discover skills → §10.
- L · Browser-opening extensions (plannotator, MCP OAuth) are allowed in workers and shown as a notice.
- M · No Claude `WorktreeCreate` → jj hooks → §9.
- N · Helix-flavoured keys in one TOML keymap (planned) → §12.
- O · Demi's own theme file, with an optional read-only import of a Pi theme JSON (rose-pine-dawn) (planned) → §12.
- P · Unknown harness records show as raw; a version is never refused (its warning was dropped in Round 7) → §3.
- Q · Mermaid via pinned `merman` with source fallback → §12.
- R (changed) · ACP schema types are the vocabulary; Demi fields in `_meta` → §7.
- S · Claude history from Demi's shim logs for sessions it ran, else the transcript JSONL leaf walk → §6.
- T · Pi sessions in `~/.local/share/demi/pi-sessions/<agent-id>/`, outside plain Pi's `/resume` picker; never deleted → §4.
- U · Claude launch env: strip `CLAUDE*`, `--permission-mode auto`, `--replay-user-messages`, no `supportedDialogKinds` yet, never `priority:"now"` → §6.
- V · Interrupt cancels dialogs, then `clear_queue`, then `abort`, returning the queue to the input; Claude: one `ctrl+c` keeps the queue, two cancel it → §6.
- W · Claude single writer: check `claude agents --json` before resume or attach → §6.
- X · XDG paths via `etcetera`; `/tmp/demi-$UID`; Demi's own `ZMX_DIR` → §4.
- Y · No vendoring; S5b's pinned render crates; full-document streaming; Demi wraps tool output → §1, §12.
- Z · `fancy` highlighting (Q32); pre-warm common grammars; list the exclusions → §14 gap 24.
- AA · The M1 session-trace hook: superseded by Round 7 and removed.
