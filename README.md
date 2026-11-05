# Demi

**One terminal to direct many coding agents.** Demi is a personal, terminal-native dispatcher and supervisor for existing agent harnesses: [Pi](https://github.com/earendil-works/pi) first, Claude Code second, ACP agents later.

- A director agent dispatches workers into any repo, each in its own **jj workspace** (a git worktree fallback for git-only repos is planned for M3, not built).
- Agents run under a background daemon and **keep running when you close the terminal**.
- One TUI shows every agent's live transcript, context %, cache hits and cost, and gathers their **questions into one inbox**.
- **Steer** any agent without stopping it, or **attach** to its real Pi or Claude Code TUI (via zmx) and hand it back.

History is loaded lazily from Demi's launch logs; `transcript.get` pages it with `before`/`limit` (latest 200 entries by default), and the TUI prepends older pages when you scroll above the loaded top. Finished logs expire after 30 days, configurable as `[logs] retention_days = 30` in `~/.config/demi/config.toml` (XDG config respected). `demi remove <agent>` frees a stopped agent's name and logs; run `demi forget <agent>` first, or pass `--forget-workspace` to forget and delete its owned workspace in the same step, after you've checked/merged it. Harness session files are never deleted; expired-log history has no automatic session-file fallback.

Every agent gets `DEMI_CACHE_DIR`, a cache directory outside its working copy: one per Demi workspace (`~/.cache/demi/ws/<id>`, deleted by `demi forget --delete-dir`), one per checkout for shared agents, none for the director. Put tool caches there with `[launch.env]` in `config.toml`, globally or per repo under `[repos."/abs/path".env]`; templates expand `{cache}`, `{workspace}` and `{repo}`, e.g. `CARGO_TARGET_DIR = "{cache}/target"`.

Demi is not an agent harness: it never runs model loops, calls providers, implements tools or manages context. It is a Rust core (one binary); plus a thin TypeScript Pi extension (`bridge/`) that gives Pi agents Demi's dispatch, result and question tools. It targets Linux and macOS only.

**Status:** M1 passed the owner's Linux dogfood on 2026-10-30. M2 directors are built and integrated; final review findings are closed, with 487 Rust tests, 12 bridge tests and independent native/PTY fake journeys passing (see STATUS for evidence and limits). Q43/Q44 are confirmed; M2-14 still needs the owner's live run. The reviewed MCP flag is deployed in `~/code/pi-extensions` (`uprqvysv`, local `master`, not pushed). macOS remains separately owner-deferred (Q42) and untested; Claude Code support is M4. Read, in order:
1. [STATUS.md](STATUS.md)
2. [docs/M1.md](docs/M1.md)
3. [docs/DESIGN.md](docs/DESIGN.md)
4. [docs/REFERENCE.md](docs/REFERENCE.md)
5. [docs/OPEN-QUESTIONS.md](docs/OPEN-QUESTIONS.md)
