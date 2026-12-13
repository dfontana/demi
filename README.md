# Demi

**One terminal to direct many coding agents.** Demi runs [Pi](https://github.com/earendil-works/pi) sessions under a local daemon. Talk to a director, let it delegate into jj workspaces, and watch progress or answer questions from one terminal. You can close Demi without stopping the agents, or hand a session over to Pi's own UI when you need full control.

## Install and start

Put Pi on `PATH`, along with [jj](https://jj-vcs.github.io/jj/) for linked workspaces and [zmx](https://github.com/neurosnap/zmx) for interactive attach.

The [private GitHub releases](https://github.com/dfontana/demi/releases) provide `demi` for Linux x64 and ARM64 (glibc 2.39 or newer, the Ubuntu 24.04 baseline; not Alpine/musl), and for Apple Silicon on macOS (built and CLI-smoke-tested on macOS 15 runners). Extract the matching archive and put its `demi` binary on `PATH`, or use [mise](https://mise.jdx.dev/):

```sh
mise use --global github:dfontana/demi@latest
mise exec -- demi --version
mise exec -- demi
```

**macOS known issue in v0.0.1:** Stopping or attaching to an agent may leave its writer cleanup unproven, blocking later work on that session. Do not bypass the writer fence. Use Linux if you need reliable stop or attach behavior.

The mise GitHub backend needs a [GitHub credential](https://mise.jdx.dev/dev-tools/github-tokens.html) with read access to this private repository's contents (for example, an existing credential supplied via `MISE_GITHUB_TOKEN`). Anonymous access won't work. If mise isn't authenticated, download the archive from GitHub while signed in.

For older Linux distributions, Intel Macs, or development, build from a checkout with the Rust toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml) and a C build toolchain (Xcode Command Line Tools on macOS):

```sh
cargo install --locked --path crates/demi
demi
```

Run [`demi repair doctor`](docs/OPERATIONS.md#diagnose-infrastructure) to check the install without starting the daemon. The client starts the daemon when needed. When updating an existing installation, follow the [upgrade runbook](docs/OPERATIONS.md#upgrade-an-existing-runtime) before replacing the binary. Demi installs its Pi extension for its own launches; there is no separate Pi plugin installation.

For repeated optimized builds of both the app and the integration-test helper:

```sh
cargo build --locked --release -p demi -p demi-it
./target/release/demi --version  # adjust if using a custom target directory
```

Local release builds keep optimization but disable LTO and cache incremental work.
CI uses `--profile dist` for smaller release archives; use that profile locally to
match the shipping settings.

## A typical session

1. Open `demi` and give the director a task with an absolute repo path. For a change you want to review, ask it to dispatch one isolated project lead. For a direct CLI dispatch, run `demi agent dispatch --isolated --name lead "Describe the task here"` in a jj checkout.
2. Select a worker to watch its transcript or steer it. Questions go to its parent and your inbox (`space i`). Use ↑/↓ or `j`/`k` to select a request and Enter to open it. In the request, Enter answers, Page Up/Down scroll the prompt, and Ctrl+X declines. Esc leaves insert mode in a text answer, backs out to the request list, then returns to the previous pane. `space o a` hands the selected session to Pi; **detaching** from zmx (`Ctrl+\`) leaves Pi in control. **Quit Pi** to return control to Demi. See [attach and recovery](crates/demi-daemon/ATTACH.md).
3. Use `space n` to open an independent director conversation and use the first chat header chooser to switch directors. Switching does not pause a thread. `space b` opens **Boards**: then `a` for the selected agent's board or `r` for repository boards. From a shell, `demi data board <AGENT> [THREAD_ID]` reads an agent board, while `demi data board --repo [REPO_ID [THREAD_ID]]` selects a repository board; `--repo` alone lists available repository boards. Output is JSON scoped to the selected board/thread (or that board index); paginate board and thread pages with `--limit <N>` and `--after <cursor>` from the previous page. Select the mode explicitly; Demi doesn't guess whether a selector names an agent or a repository. In the new-director dialog, Tab lets you optionally grant access to verified repository boards.
4. Ask the original lead to fold and reap its disposable workers, keep its own workspace, and report the workspace path, full base and tip commit IDs, tests and known limits. Inspect that exact pair with jj, or open the lead's current unlanded stack with [external review](docs/OPERATIONS.md#external-review).
5. Land the reviewed stack yourself with jj, or directly ask the director or lead to do it. For a local landing, identify the repo, bookmark and reviewed base and tip. You can also authorize remote work, such as publishing a topic branch and opening a PR, in the same instruction or as a standing delegation. The agent verifies the target and acts within that scope; review acceptance alone is not approval. Quit the TUI with `q` from the transcript.

The chat header has two choosers followed by `to <agent> · <model>`, showing the actual recipient and model. A worker’s workspace and working directory appear together on the third header line when available. Use `space g` for Directors or `space w` for Projects. You can also click a chooser, or Tab from the transcript through Directors and Projects in that order, then press Enter. In Projects, **General** opens the director's chat, leads open their own chats, and deeper workers appear as indented rows. Branches start folded: use → to expand and ← to collapse. Use ↑/↓ or the wheel to move the highlight one row at a time. Press Enter or click a row to open a chat without sending, or Esc to cancel. A `?N` badge counts that agent's open Inbox requests; answer them in Inbox. Drafts stay with their recipients. The Projects header’s **New** badge follows the current project, including its worker chats; in General, it reflects all projects under that director.

**Quiet** is the default conversation view for each chat, including **General**. It shows messages and verified child results without routine thinking or tool output. A verified result shows who wrote it; when Demi can link a parent’s reply to that exact result, it labels the reply with both names (for example, **Demi · re Atlas**). The selected agent’s own responses use a gray gutter; verified child results use colored gutters. Mixed or unverified correspondence is not attributed by guesswork.

Press `v` with the transcript focused to switch between **Quiet** and **All**, which shows thinking and tool output in source order. The header names the current view; the footer names the destination (`v all` or `v quiet`). Use `,` and `.` to select a message block. `Enter` on a selected reply or a click on its **Read**/**Unread** marker toggles its read and expanded state. Your messages and dispatch prompts stay open without a marker. Ordinary tools still expand locally. For a verified child result from `wait`, click the tool row in All to inspect its raw output while the result is unread; its separate read marker only controls the child result. Each chat remembers its presentation and explicit read state across restarts. Press `i` to focus the same composer, where `Enter` sends normally.

If the selected heading is underlined, Demi hasn’t confirmed its read state. `Enter` only refreshes it. Wait for the underline to disappear, check the marker, then press `Enter` again if you still want to change it. Demi never retries an uncertain read change automatically.

**New** remains specific to a direct lead’s own indexed settlements. Reading a copy in another chat does not clear it. The focused live tail can clear New for an exact reply displayed in full without folding it. Explicitly marking that reply unread keeps it New until you mark it read. When the source history is exhausted, Quiet can show a labeled indexed excerpt for a recent settlement without a loaded source. An excerpt does not prove the full reply was available, and a history gap does not mean anything was read.

In the message composer, `Alt+Shift+S` or `Alt+Ctrl+S` sets aside one draft per agent until you restore it into an empty composer. Stashes are kept only while this TUI is open.

In the input, type `/model ` and start typing to filter the selected agent's Pi scoped models; use ↑/↓ and Enter to choose, or Esc to keep the draft. If Pi has no resolved scope, the picker shows no choices. Configure `enabledModels` in Pi's settings, not in Demi.

Outside typing and the Board view, use `?` for keys and Space for leader actions. `space r` resumes the selected agent with targeted repair. `space t` opens **Tree** for the selected agent and its descendants: `r` resumes interrupted or rate-limited agents without repair; `x` shows the scope and asks for Enter to interrupt active agents without stopping them; `c` compacts live idle agents. `P` (uppercase) parks only settled idle workers; it leaves active turns alone (`x` first if you intend to interrupt). `p` (lowercase) wakes parked workers without submitting any prompt; a wake may wait for capacity. Held messages stay held until a deliberate Send or Resume. Interrupt skips compaction, and Compact skips busy and parked sessions without waking them. `space o` opens **Operations**: then `a` to attach, `p` to park, `P` to wake only the selected parked worker without sending a prompt, `k` to confirm killing, or `d` to confirm deleting a stopped agent and choose what to do with its workspace. Press the keys in sequence, not together; Esc cancels the whole chord. `m` reads the current banner while it is fresh. `space l` opens **Issue details** for any remaining **Check** reminder: verify the named operation before retrying. Dismissing its reminder does not verify or retry it. Model picker and attach failures also stay in **Issue details** until dismissed or the TUI closes, even after the banner expires. A **Check** entry means the outcome needs verification; an **Issue** entry can also describe a failed lookup or a definite refusal. Use `demi --help` or `demi <command> --help` for the CLI. Without the TUI, check `demi daemon status` and `demi agent ls`, then use targeted `demi agent stop` or `demi agent resume`. The CLI's `demi agent resume --all` remains unscoped; exceptional attach and cache maintenance use `demi repair`, and interrupt uses `demi message interrupt`. Set owner preferences in [Demi's config file](docs/OPERATIONS.md#configuration-and-state). See [build storage](docs/STORAGE.md) to configure Cargo output or clean up build files.

In **Issue details** (`Space l`), the highlighted reminder is already open. `Tab` and `Shift+Tab` cycle the list; scroll or drag to select text in the diagnostic. `y` sends the full diagnostic to the clipboard without display wrapping. “Sent to terminal” means a request was sent, not that the clipboard accepted it. `e` opens safe summaries of the remaining reminders in `$EDITOR`. `d` dismisses just the highlighted reminder and opens its successor at the top; `u` undoes the last dismissal while the reader is open. The live connection warning is separate, even after dismissing the last reminder. On terminals that don't report key releases, pause for a second after `d` before tapping again. `Esc` returns to where you were.

[Cut a release](docs/OPERATIONS.md#cut-a-release) · [Design constraints](docs/DESIGN.md) · [Project Desk design reference](docs/project-desk/README.md) · [Upstream integration notes](docs/REFERENCE.md) · [Contributing](AGENTS.md)
