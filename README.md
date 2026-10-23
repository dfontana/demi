# Demi

Demi is a local-first Rust coding agent with a durable, provider-neutral core and a conversation-first terminal UI. The current public command is `demi [OPTIONS]`; launching it opens the TUI (there is no `tui`, `demo`, or database-administration subcommand).

## Quick start — scripted and offline

Requires Rust 1.96.1 and a C compiler; SQLite is bundled. The default scripted provider is deterministic and makes no model-network calls. Use a disposable database:

```sh
DEMI_TRY_DIR=$(mktemp -d)
cargo +1.96.1 run --locked --offline -- --db "$DEMI_TRY_DIR/context.sqlite"
```

By default Demi stores state at `.demi/context.sqlite`. Existing current-version sessions reopen **paused**; opening the TUI does not schedule unfinished work. Send input to the visible conversation or use `/resume` to continue explicitly. `/direct` changes the foreground role for subsequent turns in this session only. Workers are durable in-process tasks, not agent subprocesses.

The scripted provider echoes input and provides a clearly labeled, non-semantic summary fixture. It does not propose tools and is not evidence of real coding quality. Selecting an external provider is a separate explicit network/cost choice; see the safety notes below. No provider, credentials, or network are needed for the quick start.

## What is implemented

- The emissary remains available while bounded in-process workers perform delegated work. Eligible model routing, default/cheap presets, session-only overrides and finite worker/fan-out limits are implemented.
- Ordinary file and Unix shell tools use the launching user's OS authority. The default emissary is inspection-only; `/direct` enables foreground file changes and shell work. Tools use the assigned working directory, but it is not confinement.
- Conversation branches preserve history and provenance; browsing or activating a branch does not rewind files, jj state, or effects. Automatic and focused `/compact` context maintenance uses nonverbatim, source-bound summaries while preserving original messages.
- Reopen is paused. Guided `/recover` offers Stop, a linked new Retry, or agent-led investigation; blocked managed-jj recovery can be explicitly confirmed in another existing directory. Old Unknown operations and leases are retained, not reset or replayed.
- User/project skill and prompt metadata is discovered automatically, with lazy inspection and an unsent prompt preview. The contextual slash picker inserts before a separate submission.
- The only public invocation is `demi [OPTIONS]`; flags configure `--db`, `--provider {scripted,openai,codex}`, `--model`/`--model-config`, model presets and context constraints, and finite `--max-workers`/`--max-fanout` limits. Session default/cheap-model overrides are also available. Built-in OpenAI/Codex adapters reject explicit thinking settings. There are no subcommands: former administration commands and TUI workspace/grant flags are removed, not compatibility entry points. See `demi --help` for the current list.

DMI-031–043 are Done within their bounded contracts. **DMI-015 remains In progress and ready but unrun/unaccepted; its formal integrated test awaits separate authorization.** DMI-043 is a separate owner-authorized Codex subscription-auth feature, Done after the final six Linux checks passed. The preserved independent review verdict is CHANGES_REQUIRED for one MEDIUM finding, fixed in one bounded pass; this is not a CLEAN review or a second review. DMI-043 is not DMI-015 evidence. Component acceptance, workspace test totals, and the earlier scripted/legacy workflow do not accept the integrated replacement or mark the MVP done. See [STATUS](STATUS.md), the [roadmap](docs/ROADMAP.md), [DMI-015's readiness matrix](docs/tickets/DMI-015-mvp-coding-workflow.md#dmi-015-readiness-matrix), and [DMI-043](docs/tickets/DMI-043-codex-subscription-authentication.md).

<a id="explicit-codex-subscription-usage--dmi-043-in-progress"></a>

## Explicit Codex subscription usage — DMI-043 Done

The default remains `--provider scripted` (zero network). To select ChatGPT/Codex subscription authentication, provide a version-1 model pool whose `default` and `cheap` presets resolve to **distinct** Codex model IDs. The `openai-codex/` prefix is canonical; the IDs below are examples, not a remotely checked model catalog or proof of account entitlement:

```sh
cat > "$PWD/codex-models.json" <<'JSON'
{
  "version": 1,
  "models": [
    {"model": "openai-codex/gpt-5.3-codex", "aliases": ["codex"]},
    {"model": "openai-codex/gpt-5.3-codex-spark", "aliases": ["spark"]}
  ],
  "default": "codex",
  "cheap": "spark"
}
JSON

demi --provider codex --model-config "$PWD/codex-models.json"
```

DMI-043 is Done within its bounded contract; the complete six-check results, preserved review history, and limits are recorded in the [ticket](docs/tickets/DMI-043-codex-subscription-authentication.md). The final workspace suite passed **640 tests / 11 ignored**, the core MSRV suite **334 / 1 ignored**, and the full Unix PTY smoke passed. The review's CHANGES_REQUIRED R1 was fixed once; no independent CLEAN or second review is claimed.

`--provider codex` uses the configured `openai-codex/<id>` models and does not require or read `OPENAI_API_KEY`; it does not fall back to billed API-key OpenAI or another provider. `--provider openai` remains the separate billed API-key route. The configured names/context metadata are not remotely verified for availability or subscription entitlement. Thinking controls are unsupported: explicit `--thinking` settings (including `off`) are rejected rather than silently ignored.

A Codex launch/reopen stays paused and does not read/create the cache or make network requests. Only explicit `/login` or user-initiated Codex work may read/refresh saved authentication; if auth is missing during work, Demi shows `/login` guidance rather than starting device login. In the Codex TUI, open the slash picker, select `/login` (the picker inserts it), then submit it with Enter. If a device sign-in is needed, a transient full-screen dialog shows the verification URL and user code. Escape cancels sign-in; Enter closes a completed dialog. Signing in never resumes an agent, sends an unsent editor draft, or retries a failed/uncertain attempt. A usable saved session may be reused/refreshed during explicit login or provider work. After an actual backend 401, only explicit `/login` conditionally expires that exact still-cached token so Rig can refresh or reauthenticate; a delayed 401 for an older token does not invalidate a newer credential.

**Credential storage is plaintext.** On Linux/macOS the OAuth JSON cache is exactly `$XDG_STATE_HOME/demi/auth/chatgpt.json` when `XDG_STATE_HOME` is absolute; otherwise it is `$HOME/.local/state/demi/auth/chatgpt.json` when `HOME` is absolute. Demi creates missing auth directories with mode `0700` and a new cache file with mode `0600`, checks existing state for private permissions/ownership, and refuses unrelated/unsafe files rather than changing or deleting them. This is ordinary filesystem permission protection—not encryption, an OS keychain, or a vault. The same OS user, root, and Demi's native shell authority can read it; no same-user isolation or secure zeroization is claimed. Demi does not import Pi/Codex CLI credentials. See [Security](docs/SECURITY.md#dmi-043-codex-authentication--implementation-and-limits) for refresh, crash, concurrency, and other limits.

## Build and test offline

The application/adapters require Rust 1.96; `demi-core` independently supports Rust 1.89. These commands run local tests and do not constitute formal DMI-015 acceptance:

```sh
cargo +1.96.1 build --workspace --locked --offline
cargo +1.96.1 test --workspace --locked --offline
cargo +1.89.0 test -p demi-core --locked --offline
```

## Platform and trust limits

Demi targets **Linux and macOS**; Windows is out of scope. The accepted final source has Linux validation only. Native macOS capabilities that are not implemented fail closed; no macOS execution or parity is claimed. Managed jj work and text-resource discovery remain unavailable/fail-closed on macOS.

Native tools have ordinary OS-user authority, including access outside the project and to same-user files, credentials, network, and local services. Shell inherits the launching environment. A working directory or jj workspace is not a sandbox; cancellation is not rollback, and joined operating-system work may wait indefinitely. Use an external sandbox/container/VM if isolation is required. See [Security](docs/SECURITY.md) and the current [acceptance evidence and limits](STATUS.md#current-acceptance-and-validation).

`docs/LEGACY-CLI.md` is a historical, non-runnable archive. Its command examples do not describe the current public CLI. No live provider, credential inspection, real user workspace/database, or old-schema conversion is authorized or required by the documented offline workflow.
