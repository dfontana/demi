# Demi

**One terminal to direct many coding agents.** Demi is a personal, terminal-native dispatcher and supervisor for existing agent harnesses: [Pi](https://github.com/earendil-works/pi) first, Claude Code second, ACP agents later.

- A director agent dispatches workers into any repo, each in its own **jj workspace** (with a git worktree fallback).
- Agents run under a background daemon and **keep running when you close the terminal**.
- One TUI shows every agent's live transcript, context %, cache hits and cost, and gathers their **questions into one inbox**.
- **Steer** any agent without stopping it, or **attach** to its real Pi or Claude Code TUI (via zmx) and hand it back.

Demi is not an agent harness: it never runs model loops, calls providers, implements tools or manages context. It is a Rust core (one binary) plus a thin TypeScript Pi extension, and it targets Linux and macOS only.

**Status:** milestone M1 (Pi core, human-driven) in progress: protocol types, shim, Pi codec, fake Pi and jj workspaces are done; the daemon, CLI, renderer, editor and TUI are not built yet. Read, in order:
1. [STATUS.md](STATUS.md)
2. [docs/M1.md](docs/M1.md)
3. [docs/DESIGN.md](docs/DESIGN.md)
4. [docs/REFERENCE.md](docs/REFERENCE.md)
5. [docs/OPEN-QUESTIONS.md](docs/OPEN-QUESTIONS.md)
