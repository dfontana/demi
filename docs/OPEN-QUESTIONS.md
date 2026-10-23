# Open questions for the owner

Only decisions that are yours to make: preference, policy, authorization or scope. Reply by number ("Q23: a") inline or in chat; answers get folded into DESIGN.md. Engineering choices we'll make ourselves are listed under **Defaults**; object to any by its letter. The Defaults were reviewed one by one on 2026-10-24. Evidence for Round 2 is in the spike results (`spikes/*/RESULT.md`) and [REFERENCE.md](REFERENCE.md).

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
- **Q26 fixtures:** conditional permission to retain the original 5 Pi and 13 Claude scrubbed recordings, only if paths, user, environment and secrets are fake/absent. A recorded scrub/audit check noted `/home/USER` and `user@example.invalid` replacements and redacted selected fields; it is not proof that every payload is secret-free. Connector/MCP server names and other payloads remain subject to review. The owner's final pre-commit review is still required; this is not blanket approval of the docs or fixtures.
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
- **Q3 logs:** dirs 0700; per-launch logs pruned on remove or after 30 days; fixtures only from disposable repos and scrubbed. The original 5 Pi + 13 Claude fixtures may be retained conditionally (Q26), but owner review is required before commit.
- **Q4 lifetime:** affected agents stay `interrupted`, with **Resume / Resume all** plus a "continue, re-check state first" message if mid-turn (DESIGN §4). No OS-specific fixes such as linger.
- **Q5 base:** `trunk()` of the target repo; dispatch can pass any revset.
- **Q6 attach:** zmx required. The TUI shows transcripts, tool rendering and the inbox; full interaction via inline-suspend attach (kitty tab as the alternate); most steering through the director; no PTY preview.
- **Q7 macOS:** equally first-class; development on Linux; no hand-written OS-specific code; cross-Unix crates. Q23's systemd limitation is accepted; the real-Mac check is still due before M1 exit (Q28).

## 3. Still open: needed before a later milestone

**Before M3 (review):**
- **Q15 · Git-only repos.** Do you dispatch into git-only repos often? Options: (a) Demi runs `jj git init --colocate` there on first dispatch; (b) git worktree fallback; (c) `shared` mode only, no isolation.
  *Rec: (b), plus a one-key offer of (a). Never colocate without asking.*
- **Q16 · Integrations beyond kitty, zmx, helix and hunk.** Other terminals (Ghostty, WezTerm on macOS?), editors or diff viewers you want first-class shortcuts for?
  *Rec: kitty-specific shortcuts only; everything else through configurable `$EDITOR`/terminal/diff commands.*

## 4. Later / nice to know

- **Q18 · More than one machine?** Do you run agents on several machines (desktop + laptop, a remote box)? Should state follow you, or is each host independent? *Rec: independent per host; remote agents later via a remote `demid` over SSH.*
- **Q19 · Adopt sessions started outside Demi** (plain Pi sessions, `claude --bg`)? S4: `--bg --resume` of a session a `-p` child holds silently forks it, and `-p --resume` of a running bg session is refused. *Rec: later; `--bg` discovery only.*
- **Q20 · Codex, OpenCode, Gemini or Cursor workers** (ACP types are now Demi's vocabulary, so an ACP adapter is mostly pass-through). Does any of them matter to you? *Rec: build the ACP adapter only when you actually use one.*
- **Q21 · Name.** Keep `demi` / `demid`? *Rec: keep.*
- **Q22 · Old jj state** in the original checkout: the uncommitted Codex-auth/Rig-ticket revision (`wzoqpvnp`) and the stale `mvp-*` workspaces. *Rec: forget `mvp-*`; keep or abandon `wzoqpvnp` as you like. Nobody has touched them.*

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
- **P. Harness version drift:** warn on untested Pi/Claude versions and show unknown records as raw events; never refuse to run.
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
- **AA. Session-trace hook:** M1 ships the first piece of `demi-bridge`, a tiny Pi hook that records session switches while attached.

## Angles you didn't ask about (sanity-check)

- **The inbox is a first-class surface:** every question or permission request from every agent lands there, with a notification and no silent timeouts.
- **Parking** saves memory (165–255 MiB per idle harness) and adds a 2–3 s relaunch. Pi did not warm the cache while idle by default in S3, so no idle cache-warming cost was observed.
- **Workspaces are separate from agents:** a reviewer can join an implementer's workspace, and a workspace outlives its agents until it's landed.
- **Profiles are shared** with your `subagent` extension (`~/.pi/agent/agents/*.md`, plus extra keys).
- **MCP OAuth is per harness,** so the same server may need authorizing once in Pi and once in Claude.
- **Interrupting Claude reads as a rejection:** after an interrupt the model won't retry the cut-off tool call unless told to; Demi's resume message says so, and your own next message may need to.
