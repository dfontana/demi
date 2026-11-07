# Demi

**One terminal to direct many coding agents.** Demi is a personal, terminal-native dispatcher and supervisor for existing agent harnesses: [Pi](https://github.com/earendil-works/pi) today, Claude Code next (M4), ACP agents later. It is not a harness: it never runs model loops, calls providers, implements tools or manages context. It is one Rust binary plus a thin TypeScript Pi extension (`bridge/`) that gives Pi agents Demi's dispatch, result and question tools. Linux and macOS only (macOS not yet tested).

- You talk to one **director** agent; it dispatches workers into any repo, each in its own **jj workspace** (`demi-<name>@`) or shared in a checkout for read-only work.
- Agents run under a background daemon and **keep running when you close the terminal**; idle workers park themselves.
- Workers' results and questions are **pushed to the director**; questions also land in your **inbox**.
- One TUI shows every agent's live transcript, context %, cost and diffstat. **Steer** any agent without stopping it, or **attach** to its real Pi TUI (via zmx) and hand it back.

Status: M1 and M2 are built and in daily use; M3 is in progress. See [STATUS.md](STATUS.md).

## Install

```sh
RUSTUP_TOOLCHAIN=1.96.1 cargo install --locked --path crates/demi
demi daemon restart   # after an upgrade; agents keep running across it
```

Needs Pi 1.4.0, `zmx` and `jj` on `PATH`.

## Use

`demi` opens the TUI on the director. Tab cycles tree → transcript → inbox → input; `?` shows the keys; `space a` attaches; `q` quits from the tree (agents keep running). `demi --help` lists the CLI (`dispatch`, `ls`, `send`, `inbox`/`answer`, `attach`, `diff`, `stop`/`resume`, `forget`, `remove`, …); most take several agents.

**Landing work is yours.** Review with `demi diff <agent>` or `jj diff -r demi-<name>@`, then land it with jj however you like, or ask the director to integrate it (it never does on its own). Squashing out of a settled agent is fine: Demi updates its stale workspace before its next turn. Don't rewrite an agent's commit mid-turn, and don't point a bookmark at a live agent's `@`. A parent that dispatched nested children has the range `<base>..demi-<name>@` to land.

**Cleaning up.** `demi forget <agent>` snapshots and forgets its workspace (edits survive as a visible commit); add `--delete-dir` once it's landed or unwanted. `demi remove <agent>` frees the name and Demi's logs (`--forget-workspace` does both). Harness session files are never deleted.

**Config** is `~/.config/demi/config.toml` (DESIGN §5 Config). Useful keys:

```toml
[launch.env]                      # every agent gets DEMI_CACHE_DIR outside its working copy
CARGO_TARGET_DIR = "{cache}/target"

[director]
name = "Demi"                     # optional; new directors default to "director"
exclude_tools = ["subagent"]      # the director delegates only through Demi

[limits]                          # reloads live
max_running = 50
writers_per_repo = 50
```

`[director]` changes apply after `demi daemon restart` with a build that supports them. An explicit `name` also renames the existing director without replacing its session or children; use that name (or its unchanged id) in CLI commands. Names are case-sensitive and must be unused by other agents. Unsetting `name` preserves an existing name; set `name = "director"` to reset it. It does not change Pi's separate `/name` session label. A director still running an older bridge needs a harness relaunch for its prompt to learn the name; metadata updates at daemon startup.

## Docs

- [STATUS.md](STATUS.md): current state, what needs review, the owner's next steps, known limits.
- [docs/ROADMAP.md](docs/ROADMAP.md): milestones and backlog.
- [docs/DESIGN.md](docs/DESIGN.md): the design, as built.
- [docs/SCOPE.md](docs/SCOPE.md): what Demi won't do.
- [docs/OPEN-QUESTIONS.md](docs/OPEN-QUESTIONS.md): questions waiting on the owner.
- [docs/REFERENCE.md](docs/REFERENCE.md): external facts with evidence.
- [docs/DOGFOOD.md](docs/DOGFOOD.md): owner try-outs, the real-Mac check, and the live-run log.
- [AGENTS.md](AGENTS.md): how agents work on this repo.
