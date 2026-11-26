# Demi

**One terminal to direct many coding agents.** Demi is a personal, terminal-native dispatcher and supervisor for existing agent harnesses: [Pi](https://github.com/earendil-works/pi) today, Claude Code next (M4), ACP agents later. It is not a harness: it never runs model loops, calls providers, implements tools or manages context. It is one Rust binary plus a thin TypeScript Pi extension (`bridge/`) that gives Pi agents Demi's dispatch, result and question tools. Linux and macOS only (macOS not yet tested).

- You start with one **director** agent and can open separate named director conversations. Demi provisions an isolated **jj workspace** (`demi-<name>@`) for a feature lead and places its workers in that workspace or independent linked workspaces as chosen at dispatch. Workspace placement is not an OS sandbox.
- Agents run under a background daemon and **keep running when you close the terminal**; idle workers park themselves.
- Workers' results and questions are **pushed to their own parent**; questions also land in your **inbox**. Other director threads don't receive them.
- One TUI shows every agent's live transcript, context %, cost and diffstat. **Steer** any agent without stopping it, or **attach** to its real Pi TUI (via zmx) and hand it back.

Status: M1 and M2 are done; M3 is in progress. See [STATUS.md](STATUS.md).

## Install

```sh
RUSTUP_TOOLCHAIN=1.96.1 cargo install --locked --path crates/demi
demi daemon restart   # stops headless launches; resume explicitly afterward
```

Needs Pi 1.4.0, `zmx` and `jj` on `PATH`.

## Use

`demi` opens the TUI on the primary director. Tab cycles tree → transcript → inbox → input; `?` shows the keys; `space a` attaches; `q` quits from the tree (agents keep running). `demi --help` lists the CLI (`dispatch`, `ls`, `send`, `inbox`/`answer`, `attach`, `diff`, `stop`/`resume`, `forget`, `remove`, …); most take several agents.

Use **`space n`** in the TUI to name and launch another director (`demi director create <name> [--task <text>]` on the CLI). Pick a director or one of its descendants in the tree, or press `g` from the tree to cycle director threads. Demi remembers each thread's selected row. When naming a peer, press Tab to optionally check verified repository boards; Enter with none checked keeps the thread unassociated. `space B` browses repository boards; lowercase `space b` still opens the Agent board. From the prompt in Insert mode, press Esc twice to return to the tree. Nothing pauses when you switch. You can ask a director to launch a separate thread with a starting task; it receives a launch receipt, not that thread's messages or results. `demi director new` still replaces only the primary session. To close a peer thread, stop it and remove its descendants first, then remove the peer (`space d` or `demi remove <name>`). Ordinary remove prunes launch logs; it does not recursively delete the peer's private cwd.

**One feature, one review.** The original lead coordinates its workers on a [pull-only board](docs/MESSAGE-BOARD.md), folds their work into one linear jj lineage and removes its disposable descendants and linked workspaces. It retains its own workspace for the [pinned review handoff](docs/FEATURE-REVIEW.md). Open `space v` or `demi review` to inspect the handoff. `demi diff <agent>` shows the current workspace diff; it's not a pinned review.

**Landing is yours.** Demi does not land, move trunk, or push. Review the pinned base and tip before landing them with jj. Don't rewrite an agent's commit mid-turn, and don't point a bookmark at a live agent's `@`.

**Placement and cleanup.** `demi dispatch --isolated [--base <revset>]` creates a linked workspace; `--shared` uses an unmanaged checkout, and `--join <workspace-id>` names an existing Demi workspace. Managed workers choose placement through `dispatch`, not by creating another checkout. `demi forget <creator>` snapshots and unregisters its workspace; add `--delete-dir` once the work is integrated or unwanted. `demi remove <agent>` frees the name and Demi's logs (`--forget-workspace` also disposes of its eligible workspace). Harness session files are never deleted. See DESIGN §9 and §5 Removal.

**Config** is `~/.config/demi/config.toml` (DESIGN §5 Config). Useful keys:

```toml
[launch.env]                      # every agent gets DEMI_CACHE_DIR outside its working copy
CARGO_TARGET_DIR = "{cache}/target"

[director]
name = "Demi"                     # optional primary name; defaults to "director"
exclude_tools = ["subagent"]      # the director delegates only through Demi

[limits]                          # reloads live
max_running = 50
writers_per_repo = 50

# Optional phone push; omit this entire section to disable it.
[notify.ntfy]
server_url = "https://ntfy.sh"
topic = "replace-with-your-private-random-topic"
```

`[director]` changes apply after `demi daemon restart` with a build that supports them. An explicit `name` renames only the primary director without replacing its session or children; use that name (or its unchanged id) in CLI commands. Names are case-sensitive and must be unused by other agents. Unsetting `name` preserves an existing name; set `name = "director"` to reset it. It does not change Pi's separate `/name` session label. A director still running an older bridge needs a harness relaunch for its prompt to learn the name; metadata updates at daemon startup.

### Phone notifications (opt-in)

Subscribe to the same server/topic in the ntfy iOS app, configure `[notify.ntfy]` above, then restart demid. `curl` must be on demid's `PATH`. Both fields are required; a partial/invalid section refuses startup. Use an HTTP(S) server URL (an optional path prefix is supported; no credentials, query or fragment) and a 1–64 character topic containing only ASCII letters, digits, `_` or `-`. Prefer HTTPS and a long, unguessable topic: topics on ntfy.sh are public, and these alerts go to that server. No authentication settings are added here. For prompt delivery from a **self-hosted server to iOS**, configure the ntfy server's [`upstream-base-url: https://ntfy.sh`](https://docs.ntfy.sh/config/#ios-instant-notifications) (and matching `base-url`); this is server-side ntfy configuration, not a Demi setting. Without it iOS delivery may be delayed substantially.

Push alerts are for **each director thread independently**, not worker completions: a question awaiting your answer, an error/rate-limit stop, or a successfully settled turn when the **director and all its descendants** have no work in progress. Unrelated human-parented workers do not block it. Within the subtree, busy, queued, starting or attached agents, open requests, queued messages, pending parent deliveries and in-flight harness receipts block the idle alert. Idle must remain stable for two seconds; row changes trigger rechecks, with a two-second periodic fallback. A newly created empty director, manual interruption and stop do not count as successful completion. Errors do not also send “finished.”

Phone alerts are independent of desktop/bell settings and TUI focus. Questions and errors notify independently, so a new question still alerts after an error. Each question or failed run gets one delivery attempt, including when an error is followed by final settlement; persistent states do not repeat on polling. Only new meaningful work in the director subtree or a new director settlement re-arms idle, not passive statistics/receipt traffic. Restarting demid does not replay historical questions or results. It expires requests from stopped headless sessions; fresh director questions and errors still alert. Renaming does not replay old attention. Manual compaction is activity, not a new agent run, and cannot re-alert an old failure or consume the next run's error alert. Only HTTP 2xx is success; redirects fail without being followed. Failed sends are best-effort, bounded, logged once and not retried; later transitions are still attempted. Normal daemon shutdown cancels and reaps in-flight curl processes before exit (forced OS termination is outside this cleanup). There is no durable push queue or delivery guarantee.

Only an ASCII title, plain-text body (director name and generic status), emoji tag and explicit normal priority (`3`) are sent. No question/error details, transcripts, Markdown, icons, click actions or attachments are published. While the director is attached to Pi's own TUI, demid has no live question/error stream; those alerts are headless-only, and attach blocks aggregate idle. The owner has tested notifications.

## Docs

- [STATUS.md](STATUS.md): current state, what needs review, the owner's next steps, known limits.
- [docs/ROADMAP.md](docs/ROADMAP.md): milestones and backlog.
- [docs/DESIGN.md](docs/DESIGN.md): the design, as built.
- [docs/SCOPE.md](docs/SCOPE.md): what Demi won't do.
- [docs/OPEN-QUESTIONS.md](docs/OPEN-QUESTIONS.md): questions waiting on the owner.
- [docs/REFERENCE.md](docs/REFERENCE.md): external facts with evidence.
- [docs/DOGFOOD.md](docs/DOGFOOD.md): owner try-outs, the real-Mac check, and the live-run log.
- [AGENTS.md](AGENTS.md): how agents work on this repo.
