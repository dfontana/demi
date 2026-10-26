# Demi

**One terminal to direct many coding agents.** Demi is a personal, terminal-native dispatcher and supervisor for existing agent harnesses: [Pi](https://github.com/earendil-works/pi) first, Claude Code second, ACP agents later.

- A director agent dispatches workers into any repo, each in its own **jj workspace** (a git worktree fallback for git-only repos is planned for M3, not built).
- Agents run under a background daemon and **keep running when you close the terminal**.
- One TUI shows every agent's live transcript, context %, cache hits and cost, and gathers their **questions into one inbox**.
- **Steer** any agent without stopping it, or **attach** to its real Pi or Claude Code TUI (via zmx) and hand it back.

History is loaded lazily from Demi's launch logs; `transcript.get` pages it with `before`/`limit` (latest 200 entries by default), and the TUI prepends older pages when you scroll above the loaded top. Finished logs expire after 30 days, configurable as `[logs] retention_days = 30` in `~/.config/demi/config.toml` (XDG config respected). `demi remove <agent>` frees a stopped agent's name and logs; run `demi forget <agent>` first, or pass `--forget-workspace` to forget and delete its owned workspace in the same step, after you've checked/merged it. Harness session files are never deleted; expired-log history has no automatic session-file fallback.

Demi is not an agent harness: it never runs model loops, calls providers, implements tools or manages context. It is a Rust core (one binary); a thin TypeScript Pi extension for directors arrives in M2. It targets Linux and macOS only.

**Status:** milestone M1 (Pi core, human-driven): tickets 01–12 and 14–20 have integrated, fake-harness-reviewed implementations (ticket 18's size-reduction target remains unmet); ticket 13's owner Linux run and real-Mac check remain pending (Mac last). The integrated product has not run against real Pi/zmx or on Mac; CI is out of scope (owner, Round 7). Directors, the Pi bridge (dispatch/result tools) and Claude are not built yet; M1 loads no Pi extension. Switching sessions while attached is unsupported: Demi continues the session it launched. The M1 audit and remaining acceptance checks are in [docs/M1.md](docs/M1.md) and [docs/audit-m1/](docs/audit-m1/). Read, in order:
1. [STATUS.md](STATUS.md)
2. [docs/M1.md](docs/M1.md)
3. [docs/DESIGN.md](docs/DESIGN.md)
4. [docs/REFERENCE.md](docs/REFERENCE.md)
5. [docs/OPEN-QUESTIONS.md](docs/OPEN-QUESTIONS.md)
