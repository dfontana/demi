# Open questions for the owner

Only decisions that are yours to make: preference, policy, authorization or scope. Reply by number ("Q23: a") inline or in chat; answers get folded into DESIGN.md. Engineering choices we'll make ourselves are listed under **Defaults**; object to any by its letter. The Defaults were reviewed one by one on 2026-10-24. Evidence for Round 2 is in the spike results (`spikes/*/RESULT.md`) and [REFERENCE.md](REFERENCE.md).

## 0c. Round 7 answered in chat 2026-10-25 (pre-run scope; folded into M1.md tickets 21–24)

- **TUI lifecycle controls:** build park, kill and resume (and Resume all) in the TUI before the owner runs (ticket 21).
- **Pi RPC framing:** build the 8 MiB record cap and oversized `agent_end` handling (ticket 22).
- **Version warnings: dropped.** No untested-harness-version warning and no shim version check. This reverses Default P's warning; unknown records still decode as `raw`.
- **Spawn profile/MCP/limits:** these fields are M2 scope. Until M2, a spawn that sets `profile`, `mcp` or `limits` is **rejected** with an error naming the field, rather than silently ignored (ticket 23).
- **Budgets:** measure first-paint and sustained-streaming once with the fake harness and record the numbers; no new machinery (ticket 24).
- **CI: out of scope.** The GitHub Actions workflow is removed. The real-Mac check (Q28) is the only macOS evidence.
- **Resume-after-crash-mid-dialog fixture (gap 27):** not needed; the dogfood check covers it.
- **Session switch while attached: out of scope** (revised the same day, replacing an earlier "new session marker" answer). Demi-managed sessions realistically aren't switched, and supporting it was the main source of complexity. Demi always continues the session it launched; work done after `/new`/`/resume`/`/fork`/`/clone` stays in Pi's files but is not shown, and the agent returns to its own session on exit. The session-trace hook, `--extension` loading, drift detection and session-ref updates are removed (ticket 25); the bridge returns in M2 for director tools.
- **Transcript while attached:** paused is fine. Demi does not need to update its view while the owner is attached; it catches up on detach/exit. Live session-file tailing (§8) is dropped, not deferred.

## 0b. Round 6 answered in chat 2026-10-25 (M1 design audit; folded into M1.md tickets 14–20)

The audit reports are in [audit-m1/](audit-m1/). The owner's calls:
- **A · Q38 nested base:** freeze the parent first (snapshot, `jj new`) and base the child on the frozen `@-`.
- **B · Writer exclusivity:** the lease plus one flock. Drop the mkdir/PID fence and the `sh` wrapper; a small `demi` exec helper runs interactive Pi holding the agent's existing `shim.lock`. (This guards one agent's session file against Demi's RPC Pi and the attached TUI Pi at once; agents never lock each other.)
- **C · Hydration:** use Pi's `get_entries` (keeps pre-compaction history) now.
- **D · Poll vs push:** push now. "Polling wastefully now is pointless. If we can't get a good enough simple foundation there's bigger problems."
- **E · History cost:** fix now: replay only what is live, load the rest lazily, add retention and removal. A foundational problem.
- **F · Pi knowledge out of the daemon:** do now.
- **G · Editor:** keep `/` for slash commands; drop the `0`/`$` aliases; don't add `f`/`t`/`A`/`I`/`p`.
- **H · Density:** drop the blank lines; keep it compact. Thinking renders as another dense, expandable tool-style row for now (a frameless, paragraph-at-a-time thinking view above tool calls is a possible later step).
- **I · Process:** avoid over-engineering niche, unconfirmed cases (no new crash-window machinery without an observed failure). Review like the user, in addition to the other reviews.
- **J · Mac and dogfood:** after the foundation work, not before.
- **Pre-run fixes:** all accepted (crash classification with exit code and stderr tail; restart during an attach wait keeps waiting; queue restore on interrupt; terminal-default colours; informative tree rows; bell on new questions; a lease release escape hatch; workspace snapshot, forget and root-base guard).

## 0a. Round 5 answered in chat 2026-10-24 (folded into DESIGN.md)

Open questions:
- **Q38 subagent base:** an agent spawned from inside a Demi workspace starts from that workspace's `@`; everything else from `trunk()`; an explicit base wins.
- **Q15 git-only repos:** always offer `jj git init --colocate` first (never without a yes); on no, use a git worktree.
- **Q16 integrations:** kitty only, behind a terminal strategy so other terminals can be added later.
- **Q18 machines:** remote hosts soon: M5, right after M4. Each host keeps its own daemon and state.
- **Q19 adopting outside sessions:** never.
- **Q20 ACP agents:** later, only once one is actually used; hide attach for agents with no TUI (gap 18).
- **Q21 name:** keep `demi` / `demid` / `demi-bridge`.
- **Q22 old jj state:** forget the `mvp-*` workspaces (done; directories left on disk) and abandon `wzoqpvnp`. **Not done:** `wzoqpvnp` is the parent of the reset revision and is checked out in the original `~/code/demi` workspace, so abandoning it would move the whole reset and M1 history onto the commit before it and could cause conflicts. **Q22a (owner): keep it** as the reset's base; nothing changes.

Design gaps (DESIGN §14):
- **Gap 28 rate limits:** a configurable pattern list on Pi's final retry error (429, rate limit, usage limit, quota); Claude `rate_limit_event` rejected.
- **Gap 29 MCP inherit:** `demi-bridge` reuses the shared child-environment registry and the `mcp` extension's snapshot handoff; no extension change.
- **Gap 13 bridge loading:** `--extension <path>` on every Pi launch Demi makes; `~/.pi` untouched.
- **Gap 14 `--mcp` flag:** exactly the named servers, saved state ignored; unknown names warn and are skipped.
- **Gap 17 Claude residuals:** M4 live fixture recording pre-authorized on S4 terms (Haiku, low effort, about $0.10; owner checks fixtures before commit).
- **Gap 24 C compiler:** accepted for `helix-core`.
- **Gap 20 Claude attach with background tasks:** wait for the turn, then warn and offer attach anyway / keep waiting / interrupt.
- **Gap 3 Claude session drift:** per-process `SessionStart` hook plus `claude agents --json`.

## 0. Rounds 3–4 answered in chat 2026-10-24 (folded into DESIGN.md)

- **Q35 director answers:** the director answers what it knows and escalates the rest; left to the model via its prompt, no hard gate.
- **Q36 `rpiv-ask-user-question`:** no upstream PR. It works as is (S3 live: sequential select/input dialogs in the inbox; Demi's interrupt cancels open dialogs explicitly); only the UX is degraded.
- **Q37 landing:** none in Demi; the owner merges with jj.
- **Q13 notifications:** desktop + bell + kitty badge is enough; phone push revisited later.

- **Q32 highlighting:** pure-Rust `fancy`, not Onig. (`helix-core`'s `tree-house` still needs a C compiler; DESIGN §14 gap 24.)
- **Q33 markdown:** accept `tui-markdown`. One implementation only: a pulldown-cmark renderer replaces it later only if it isn't good enough.
- **Q34 Claude trust:** no setup command. Prefer launching with trust disabled; otherwise prompt the user and write the file. Headless workers already skip the dialog (`claude --help`); the attach-time prompt-and-write flow in DESIGN §8 is a proposal.
- **Q12 extensions:** no Demi-specific code in any extension except Demi's own (`demi-bridge`). The `mcp` extension gains a generic CLI flag listing servers to enable (they're off by default). Leave pane-control alone. No `/vibe` guard (it may never merge). Q11 is moot.
- **Q10 requests:** the director is the owner's envoy. Requests go to the director first; it curates for the owner. The owner has an inbox to respond, and the director gets tools to manage the inbox on the owner's behalf when asked.
- **Q9 cost/rate limits:** always show cost. A rate-limited agent counts as **stopped** (not queued); resume is decided with the director. No automatic harness switching; a manual handoff (session ids) on request.
- **Q14 landing:** directors may create workspaces; merging into trunk is the owner's alone.
- **Q17 Claude permission mode:** `auto`, always.

## 1. Round 2 answered in chat 2026-10-24 (folded into DESIGN.md)

- **Q23 systemd teardown:** accept and document the risk; no Linux-only wrapper. A `.service` launch or stopped `.scope` can still kill agents.
- **Q24 editor:** real Helix behavior is authoritative; the Pi extension was best-effort. S6's 58 passing tests do not establish full Helix compliance: M1 must record/rewrite the divergent Pi-spec cases.
- **Q25 rendering:** no vendored code; use pinned crates. Prefer `merman`; only markdown and diff rendering are needed. About 90% of tool calls should be one-line rows; mouse/Enter expands details, and attaching gives full detail. S5b findings are folded in; see [result](../spikes/s5b-render-pinned/RESULT.md) and [survey](../spikes/s5b-render-pinned/SURVEY.md).
- **Q26 fixtures:** conditional permission to retain the original 5 Pi and 13 Claude scrubbed recordings, only if paths, user, environment and secrets are fake/absent. A recorded scrub/audit check noted `/home/USER` and `user@example.invalid` replacements and redacted selected fields; it is not proof that every payload is secret-free. Connector/MCP server names and other payloads remain subject to review. **Final check done:** the owner approved committing the recordings on 2026-10-24.
- **Q27 S4 leftovers:** leave them.
- **Q28 real-Mac run:** yes, required **last, before M1 exit**. It remains unverified; remind the owner.
- **Q29 capacity:** machines have ≥ 24 GB RAM; use 8 global agents, 4 per Claude account, 3 writers per repo, and park idle workers after 20 minutes.
- **Q30 Claude trust:** convey the trust prompt; manual owner trust and a warning before attaching in untrusted dirs are accepted. Existing checks observed parent trust covering children, `--trust-workspace` rejected by the main CLI, and `CLAUDE_BG_WORKSPACE_TRUSTED` ignored interactively; they do not prove no other pre-trust mechanism exists. A one-time `demi setup claude-trust` is a proposed mechanism only, not implemented or owner-approved.
- **Q31 Claude config in workers:** intentionally accept inherited plugins, user hooks and CLAUDE.md; this is advantageous/by design.

**Note (owner):** only the questions asked in chat have been reviewed. Explicit answers above are decisions; the **Defaults** list and all other detailed design remain proposals pending owner review.

## 2. Round 1 answered 2026-10-23 (folded into DESIGN.md)

- **Stack:** Rust core + thin TS `demi-bridge`; the shim is native Rust; the renderer draws Demi's own normalized items.
- **Q1 live calls:** authorized for S3 (Pi, Luna) and S4 (Claude, Haiku), minimal thinking, subscription billing. Done.
- **Q2 policy:** personal-only.
- **Q3 logs:** dirs 0700; per-launch logs pruned on remove or after 30 days; fixtures only from disposable repos and scrubbed. The original 5 Pi + 13 Claude fixtures are retained and approved for commit (Q26, 2026-10-24).
- **Q4 lifetime:** affected agents stay `interrupted`, with **Resume / Resume all** plus a "continue, re-check state first" message if mid-turn (DESIGN §4). No OS-specific fixes such as linger.
- **Q5 base:** `trunk()` of the target repo; dispatch can pass any revset.
- **Q6 attach:** zmx required. The TUI shows transcripts, tool rendering and the inbox; full interaction via inline-suspend attach (kitty tab as the alternate); most steering through the director; no PTY preview.
- **Q7 macOS:** equally first-class; development on Linux; no hand-written OS-specific code; cross-Unix crates. Q23's systemd limitation is accepted; the real-Mac check is still due before M1 exit (Q28).

## 3. Still open

None. Every question and design gap needing an owner decision was answered on 2026-10-24 (Round 5, above). New questions go here as they come up.

## Defaults (reviewed by the owner 2026-10-24)

All accepted as written except **D, F, J, R**, which the owner changed (marked).

- **A. Shims:** one `demi shim` per agent, detached by fork + `setsid` only; no systemd scopes or launchd jobs. The systemd teardown risk is accepted (Q23).
- **B. Daemon start:** auto-spawned by the first `demi` (tmux-server style); no service-manager units.
- **C. Parking and concurrency:** concurrency limits queue new dispatches (rate limits stop agents instead, Q9); 8 global agents / 4 per Claude account / 3 writers per repo; idle workers park after 20 min, directors never auto-park. Machines have ≥24 GB RAM. Parking is for memory only: Pi doesn't warm caches while idle by default.
- **D. Director (changed):** one global director you always work with; `demi` opens it. Any agent can spawn its own subagents; their results and requests go to that parent, which answers or escalates toward the director and owner. A full director context → start a fresh director session.
- **E. Nesting:** `maxDepth` 2; nested subagents inside a harness aren't Demi agents and aren't limited by Demi.
- **F. Workspace location (changed):** central `~/.local/share/demi/workspaces/<repo>/<id>`, configurable, and **colocated**: `jj workspace add --colocate` also makes it a real git worktree (verified, jj 0.46.0).
- **G. Build caches:** per-repo opt-in env (e.g. a shared `CARGO_TARGET_DIR`); none by default.
- **H. Read-only work** (scouts, reviewers) runs `shared`, with no workspace.
- **I. After merging:** Demi offers to forget the workspace and never does it automatically. It deletes the directory only if Demi created it.
- **J. Worker MCP (changed):** `inherit` the parent's enabled set by default; a profile list or explicit dispatch selection overrides.
- **K. Skill scoping:** not in MVP; harnesses discover skills lazily.
- **L. Browser-opening extensions** (plannotator, MCP OAuth) in workers: allowed, and shown as a notice.
- **M. Claude's `WorktreeCreate` → jj hooks:** not in MVP.
- **N. Keymap:** helix-flavoured everywhere (`space` leader, `g` goto, `,`/`.` tool rows), all in one TOML keymap.
- **O. Theme:** Demi's own theme file, with an optional read-only import of a Pi theme JSON (rose-pine-dawn).
- **P. Harness version drift:** ~~warn on untested Pi/Claude versions~~ (dropped, Round 7); show unknown records as raw events; never refuse to run.
- **Q. Mermaid:** pinned `merman` with source fallback; this matches the owner's Q25 preference. Exact features and width policy are proposed in S5b.
- **R. Internal vocabulary (changed):** ACP schema types from pinned `agent-client-protocol-schema =1.12.0` (types only); Demi-specific fields in `_meta`; Demi types only for daemon state.
- **S. Claude history:** hydrated from Demi's own shim logs for sessions Demi ran; otherwise the transcript JSONL via the S4 leaf-walk recipe.
- **T. Pi session files:** Demi agents' Pi sessions live in `~/.local/share/demi/pi-sessions/<agent-id>/` (`--session` + `--session-dir`), so drift detection sees only that agent's files. They don't appear in plain Pi's `/resume` picker, and Demi never deletes them. Object if you want them in Pi's own tree.
- **U. Claude launch env:** strip every inherited `CLAUDE*` variable; always pass `--permission-mode auto` (Q17); `--replay-user-messages` on; don't send `supportedDialogKinds` until Demi renders one; never send `priority:"now"`.
- **V. Interrupt:** Pi cancels open dialogs, then `clear_queue`, then `abort`, and puts the cleared queue back in the input box. Claude: one `ctrl+c` keeps the queue (it runs next), two cancel it. Turns Claude starts by itself (background task completions) are accepted as ordinary turns.
- **W. Claude single writer:** before any resume or attach, check `claude agents --json` for another process on the session id and refuse with a notice.
- **X. Paths:** `etcetera`'s XDG strategy on both OSes; one short socket per shim at `/tmp/demi-$UID/s/<id>.sock`; zmx sessions in Demi's own `ZMX_DIR` (`/tmp/demi-$UID/zmx`), so they don't show in your plain `zmx list`.
- **Y. Rendering:** no vendoring. S5b's exact-pinned proposal is `tui-markdown 0.3.12` (default features off), `pulldown-cmark 0.13.5`, `syntect 5.3.0` + `two-face 0.5.2+bat-0.26.1`, `similar 3.2.0`, `merman 0.9.2`, `unicode-width 0.2.2` and `unicode-segmentation 1.13.3`; `ratatui 0.30.2` core. `demi-render` has no tokio/crossterm dependency. `tui-markdown` is experimental but accepted (Q33); see [S5b](../spikes/s5b-render-pinned/RESULT.md). Streaming re-renders the full document with a conservative stable prefix; there is no tail-only cache. Demi wraps tool output.
- **Z. Highlighting:** decided by the owner (Q32): pure-Rust `fancy`; pre-warm common grammars off the UI thread and list the grammars two-face excludes.
- **AA. Session-trace hook:** M1 ships the first piece of `demi-bridge`, a tiny Pi hook that records session switches while attached. *Superseded by §0c (Round 7 revision): removed in ticket 25.*

## Angles you didn't ask about (sanity-check)

- **The inbox is a first-class surface:** every question or permission request from every agent lands there, with a notification and no silent timeouts.
- **Parking** saves memory (165–255 MiB per idle harness) and adds a 2–3 s relaunch. Pi did not warm the cache while idle by default in S3, so no idle cache-warming cost was observed.
- **Workspaces are separate from agents:** a reviewer can join an implementer's workspace, and a workspace outlives its agents until it's landed.
- **Profiles are shared** with your `subagent` extension (`~/.pi/agent/agents/*.md`, plus extra keys).
- **MCP OAuth is per harness,** so the same server may need authorizing once in Pi and once in Claude.
- **Interrupting Claude reads as a rejection:** after an interrupt the model won't retry the cut-off tool call unless told to; Demi's resume message says so, and your own next message may need to.
