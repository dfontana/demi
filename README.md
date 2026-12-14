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

1. **I delegate.** I open `demi` and give my director a task and an absolute repo path in **General**. For a change I want to review, I ask it to dispatch one isolated lead in a jj workspace. Placement and the exact base are fixed at dispatch; I tell the lead which work should share a workspace and which needs a separate one. `Space g` switches directors; `n` in that chooser creates an independent director without pausing the others.
2. **I follow the project.** `Space w` opens the **Project Desk**. General is my conversation with the director. I open a lead's project overview, expand with → to reach its workers, or choose **Look at lead** to inspect its actual chat without taking over. I use `Space n` in General for a focused discussion with the **same director session**, even before there is a project. In a project's Overview, `n` starts a project discussion with the director (`Space p n` also works from that project). Opening sends nothing. From a saved topic row, `r` renames it; `l` lets me review and link an unlinked director topic to a project without moving the conversation. I check the recipient, discussion and handler before writing; a draft never follows me to a different conversation. **Set aside** (`Space p s`, then `s` on the review) locally hides a verified director-handled project from this TUI's active Desk list; it does not stop or suspend work.
3. **I decide whether to intervene.** `Space i` opens **Inbox**. I review and answer the exact request there, without taking over the branch or sending my chat draft. If I want to steer the lead and manage its branch instead, I use **Work directly** (`Space p d`) and confirm; Take changes the handler but sends no answer or chat message. I stay responsible after I navigate away. **Hand back** (`Space p h`) reviews any pending decision and lets me add a separate return note; I use `Space p c` to check the handler, exact transfer and note status without trying again. A recent success notice can be reopened with `Space c n` while available; it is a summary, not the transfer receipt. [Transfer and recovery](docs/OPERATIONS.md#check-before-retrying).
4. **I inspect before landing.** I ask the original lead to fold and reap its disposable workers, keep its own workspace, and report the full base and tip, location, tests and limits. I inspect that pair with jj, or open the project's current unlanded stack with [external review](docs/OPERATIONS.md#external-review). I land it myself, or explicitly authorize the director or lead to do it. I identify the repo, bookmark and reviewed endpoints; a local landing is not permission to push, and review notes, boards and tool results aren't owner approval.
5. **I leave work running.** `Space q` reviews quitting the TUI, not stopping the daemon or agents. After checking local drafts and attachments, I press `q` again, not Enter. To borrow an exact session in native Pi, I review `Space a a` and press `a` again to attach. **Quit Pi** to return the writer; **detaching** zmx (`Ctrl+\`) leaves Pi in control. [Attach and writer recovery](crates/demi-daemon/ATTACH.md).

### Three separate signals

- **Updates** (`Space u`) is the only progress signal. It shows one entry per project with a qualifying reply newer than your cutoff; the same checkpoint drives the header count and the Desk's **Update** label. `a` acknowledges the selected progress row or open excerpt, then advances after confirmation. Use `b` on the list to acknowledge only the visible progress rows at once. Neither key folds a reply, answers a request, or acknowledges delivery; later arrivals still count. A Desk status marked `!` warns of incomplete history, not new progress.
- **Inbox** (`Space i`) holds open questions and decisions. ↑/↓ selects and Enter opens the exact form; follow its own answer controls. Esc backs out without submitting. If the request closes, an open form cannot answer the next one by accident. When available, `r` on the list opens TUI-local saved answer text left behind by a closed request; `y` copies it. This is not a history of submitted answers.
- **Issues** (`Space l`) holds local diagnostics and **Check** reminders for unconfirmed operations. Dismissing one doesn't check, undo or retry anything. Connection status is separate.

**Quiet** keeps the routine tool and thinking output out of chat. In General, compact project progress and linked topics rely on verified sources; mixed or unverified conversation remains visible. `Space v` switches to **All** for the source transcript in order. Use `,` / `.` to select a block and Enter to collapse or expand it, or click its arrow: `▾` is expanded and `▸` is collapsed. If the selected reply heading is underlined, Enter checks its fold state first. A second deliberate action changes the fold after confirmation. Browsing and folding never acknowledge Updates. Use `i` to write.

Use **Space** for commands and **`?`** for keys in the current view. Type the chord one key at a time; Esc cancels. In Insert, Space and `?` are text: leave typing first. `Space c n` opens the current recent notice only while it is still available. In Normal mode, `Space c s` immediately stashes the current draft or restores its stash into an empty composer. It never sends and never overwrites either draft. `Alt+Shift+S` and `Alt+Ctrl+S` still work in the composer. Stashes are local to the TUI and the exact conversation. See the [shortcut migration and CLI recovery map](docs/OPERATIONS.md#find-an-action-after-upgrading), [config](docs/OPERATIONS.md#configuration-and-state), and [build storage](docs/STORAGE.md). Demi [is not a sandbox](docs/DESIGN.md#2-product-model).

In **Issue details** (`Space l`), the highlighted reminder is already open. `Tab` and `Shift+Tab` cycle the list; scroll or drag to select text in the diagnostic. `y` sends the full diagnostic to the clipboard without display wrapping. “Sent to terminal” means a request was sent, not that the clipboard accepted it. `e` opens safe summaries of the remaining reminders in `$EDITOR`. `d` dismisses just the highlighted reminder and opens its successor at the top; `u` undoes the last dismissal while the reader is open. The live connection warning is separate, even after dismissing the last reminder. On terminals that don't report key releases, pause for a second after `d` before tapping again. `Esc` returns to where you were.

[Cut a release](docs/OPERATIONS.md#cut-a-release) · [Design constraints](docs/DESIGN.md) · [Project Desk design reference](docs/project-desk/README.md) · [Upstream integration notes](docs/REFERENCE.md) · [Contributing](AGENTS.md)
