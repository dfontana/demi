# Operating Demi

## Configuration and state

Demi uses XDG paths on Linux and macOS. Configure it in
`$XDG_CONFIG_HOME/demi/config.toml` (default `~/.config/demi/config.toml`).
For example:

```toml
[director]
name = "Demi"
exclude_tools = ["subagent"]
```

The optional name affects the primary director, not its Pi `/name` label or peer names. To reset a previously configured name, set it explicitly to `"director"`; removing the key keeps the saved name. Excluding the Pi `subagent` tool from directors keeps their delegation in Demi, not in a second orchestrator. Other than `[limits]`, which reloads live, config is read at daemon startup; expect launch settings to affect new processes, not an existing Pi session.

- For diagnostics, look in `$XDG_STATE_HOME/demi` (default `~/.local/state/demi`), notably `demid.log`. The state directory also holds the agent registry. Back up a consistent SQLite database (a SQLite backup, or a quiesced copy including applicable WAL state), not just the main file of an active writer.
- Pi session files and linked workspaces are under `$XDG_DATA_HOME/demi` (default `~/.local/share/demi`). Logs and build caches are not substitutes for session files or source backups.
- The socket and Demi's zmx runtime default to `/tmp/demi-$UID`. If overriding with `DEMI_RUNTIME_DIR`, keep the path short. For alternate executables or wrappers, set `DEMI_PI_COMMAND` and `DEMI_ZMX_COMMAND` as nonempty JSON argv arrays in the daemon environment, not shell snippets.

## Uncertain queue changes

Pi reports queue entries as text, not request IDs. If identical inputs, an input transformation or a missing queue event make the sender unclear, Demi can display a message without confirming who sent it. Interrupt or dequeue can report that Pi cleared items whose senders it could not identify. Only attributable text is returned as yours. If some entries were recovered and others omitted, look for a warning alongside the returned messages (in Issue details in the TUI). “Interrupt requested” confirms the request and queue response, not that the turn has already stopped. Check the session and the remaining queue before sending anything again; that warning does not mean the original input ran or that it was safely cancelled.

## Diagnose infrastructure

Run `demi repair doctor` for a read-only report, even before starting Demi.
It shows the effective paths, including the main SQLite file (SQLite may
also maintain `-wal` and `-shm` sidecars), and checks Pi, jj, and zmx. If
configured, it also checks curl for ntfy and the external review executable.
These are runtime programs, not build tools such as Cargo or a separate
SQLite CLI; SQLite is bundled in Demi.

Executable checks use the caller's config, working directory, and `PATH`,
not those of a running daemon or agent. For wrappers, Demi checks only the
first argv entry. “Available” means an executable file was found; it does not
verify versions, interpreters, wrapper targets, credentials, or services.
The daemon check sends a short hello to the selected local socket if present;
it never starts or stops the daemon, opens the database, or lists agents.
Missing tools or an offline daemon are findings, not command failures.
The report uses Demi's TUI palette on terminals. Exact colors depend on the
terminal. Redirected output, an unset or `dumb` `TERM`, and `NO_COLOR=1`
(or any non-empty `NO_COLOR`) produce plain text.

## Review artifacts

Artifact hosting is off unless you add a startup-only port and run
`demi daemon restart`:

```toml
[artifacts]
port = 4873
```

With `host` omitted, the viewer binds only `127.0.0.1` (IPv4). On a trusted
LAN you can opt in with `host = "workbox.home"` (a literal DNS name) or
`host = "{hostname}.home"` in the same table. At startup, demid replaces
`{hostname}` in the first label with the short first label of its own system
hostname and lowercases the result. `{hostname}` alone also works if that
short name resolves on the daemon and browser devices. This is a per-device
name, not a stable alias: after a device rename and daemon restart, fetch new
links, or use a literal DNS alias you manage.

`.home` only works if your router or other local DNS serves it. `.local` is
normally multicast DNS (mDNS): `"{hostname}.local"` works only if the host
advertises that name and both devices resolve it. Demi doesn't publish or
configure names. Use the name from the receipt rather than an IP or alias.

An explicit host must resolve at startup to exactly one distinct IPv4 address
on an active local non-loopback interface. Invalid names, lookup failure or
timeout, a busy port, or an unavailable store leave the viewer unavailable
without falling back to loopback. Dispatch still works and no usable links
are issued. Check `demid.log`, fix the problem, then restart.

1. Ask the agent to prepare a static review. In Pi, put only the files intended
   for disclosure under `$DEMI_ARTIFACT_STAGE/<key>/` and call
   `artifact_publish({key, title, entry, files})`. `entry` must be one of the
   explicitly listed files. Launch or reattach the agent after enabling hosting
   so Pi receives its own stage. This directory is input, not a web root.
2. Select a chat in the TUI and press **Space**, then lowercase **a** for
   publications by that agent and its registered descendants. Each row names
   its creator. Use **Enter** to copy the highlighted link and **Ctrl+R** to
   refresh the list. Or run
   `demi data artifacts ls [--creator ID]` in an owner shell for current receipts
   and the owner catalog link. Nothing opens a browser automatically.
3. Ask the same agent to publish the same key to revise the bundle. Reload the
   same URL; the manifest is replaced as a whole. A rejected update leaves the
   last successful publication intact.
4. Park, stop, attach and restart retain publications. Removing their creator
   unpublishes them even if the workspace is kept or the viewer is off. Run
   `demi data artifacts remove --creator ID KEY` to unpublish just one key.
   For durable delivery, ask the agent to copy files to a chosen location
   before removing its record. There is no artifact version history.

Use static HTML, Markdown (with supported Mermaid diagrams), UTF-8 plain text
(`.txt`), CSS and local raster images. HTML scripts are not executed; external references are inactive
and network-bearing styles are not supported. JS-dependent sites need a static
export. The store under `$XDG_DATA_HOME/demi/artifacts/v1/` contains disposable
previews, not source backups. The store limits live payload to 512 MiB and reuses
freed pages; the SQLite file is capped at 640 MiB before transient rollback
journals. Deleting a publication doesn't necessarily shrink the file. The
owner-writable staging area is not an OS disk quota. If Demi can't verify a
reaped creator's staging directory, it leaves those inputs alone and logs a
cleanup warning; the publication is still gone.

### Annotate an entry

Open the artifact link to read and follow links inside the bundle. Turn on
**Comment mode** to mark up its entry page. Click or tap once to outline a
target, then pick the same target again to open the editor. With a keyboard,
Tab to the target and press Enter twice. To comment on part of a block,
select its text and choose **Comment on selection**. Check the quotation,
type your comment, then choose **Save**. Esc or a tap outside the editor
closes it without saving; **Comments** lets you resume a typed draft. Turn
the mode off to follow links again. Older publications without a review
rendition can still be read normally.

A gray outline marks a verified target with a saved comment; the active
outline shows what you picked. Open **Comments** to read the list or use
**Copy all**. Choose a comment’s target label to see its reference on the
page. From Read, this opens Comment mode; turn it off to return to the
passive preview. Earlier-version and unmatched labels are plain text. If the
rendition can’t show the exact target, it won’t substitute a similar one.
Use the pencil beside the number to edit or delete the comment instead.
Comments stay in this browser profile at this viewer origin (including port);
the server never receives them. After a republish, reload the page. Older
comments retain their quotations until you explicitly reattach them. Deleting
and recreating a key starts a new set. Copy before unpublishing or clearing
browser data. If the
browser can't copy automatically, the viewer selects the exact text for you
to copy manually. Choose the recipient yourself, inspect what you paste, and
send it there.

Treat review links as private capabilities: anyone who can reach the listener
and has a link can read that artifact's current and future revisions until
deletion. The catalog link lists all artifacts; don't share it. The viewer is
plain HTTP, with no HTTPS or login/authentication. Use LAN mode only on a
trusted network; someone who can observe traffic can read previews and copy
links. Do not expose this port publicly or on an untrusted network. Demi does
not isolate agents running as the same Unix user.

For loopback mode from a remote daemon, forward the same port on the browser
device (change both values if configured differently) and keep SSH open:

```sh
ssh -N -o ExitOnForwardFailure=yes \
  -L 127.0.0.1:4873:127.0.0.1:4873 owner@buildbox
```

Open the receipt URL as-is. A forward on a laptop does not serve a phone; the
phone needs its own local SSH forwarding support. Some mobile SSH apps pause
when backgrounded.

## External review

Enable one external reviewer in the **TUI client's** `$XDG_CONFIG_HOME/demi/config.toml`
(default `~/.config/demi/config.toml`). Use an argv array, not a shell snippet.
The executable must implement the [tuicr 0.30 CLI](https://github.com/agavra/tuicr/blob/v0.30.0/docs/CLI.md)
including its startup marker and saved-review JSON commands. Use the executable
or a launcher prefix, not additional viewer scope flags. Hunk is not supported
by this contract. Use zmx 1.0.2 (the TUI reads the existing `DEMI_ZMX_COMMAND`
argv override when set); no daemon configuration change is needed.

```toml
[review]
command = ["tuicr"]
```

1. Select the original isolated project lead and press **`space e`**. This
   resumes that lead's live viewer, or opens the recorded unlanded JJ stack.
   Demi uses the current local bookmark identified by the repository's
   `trunk()` and requires a linear, conflict-free stack on that bookmark.
   The dispatch base must already be in the bookmark's history; Demi does
   not guess a base for a diverged stack. It omits trailing empty commits
   and reports when nothing is unlanded or
   no safe target can be identified. Demi does not snapshot: unsnapshotted
   files are not in the comparison. Tuicr receives the resolved commit IDs,
   but its native JJ commands can snapshot or auto-update a stale checkout.
2. In tuicr, put the cursor on a changed line, press `c`, write a note and
   press Enter. **`Ctrl+\`** detaches to Demi; **`space e`** resumes.
   **`:wq`** closes the viewer and leaves saved notes
   in tuicr. The lead's Pi session is not attached or paused. Use a direct
   tty; an outer zmx or an SSH/mobile client may intercept the detach chord.
3. On return, new or edited notes from that saved review are added to an
   **empty** chat draft for the selected lead. Demi leaves existing drafts
   alone and reports if notes stayed in tuicr. Returning from the same
   review again can pick up those notes once the draft is empty. Use ordinary
   chat **Send** to deliver feedback; opening, detaching and quitting do not
   send anything or wake the lead.

tuicr owns its saved notes and display rules (including `.tuicrignore`).
Its JSON reports viewer paths and old/new line ranges, but not the commit
subset behind each note or both paths of a rename. Demi labels these anchors
as viewer-relative, not verified line numbers in the pinned endpoints. For
exact attribution, check the lines in tuicr and describe the relevant commit
or rename in the comment.

Demi remembers one review per TUI, including the exact saved file it bound
for its last range. It does not adopt unknown pre-existing reviews or
restore reviews on restart. Saved notes still belong to tuicr. A detached
viewer can survive closing Demi; from a separate terminal, list it with
`ZMX_DIR=<Demi runtime>/review-zmx zmx list --short`. Only attach to the
exact live name shown (unset `ZMX_SESSION` and `ZMX_SESSION_PREFIX`); quit
in tuicr rather than opening a missing name. No cleanup deletes tuicr data.

## Upgrade an existing runtime

**Registry 2 is a fresh-state boundary.** There is no in-place conversion.
The new daemon refuses a previous or unversioned registry before applying
its schema. It does not create replacement agents. A previous binary may
rename a newer registry and silently start an empty one.

To switch, first quiesce **all** writers and clients using the old runtime as
described below. Keep a consistent backup of the old state and data directories,
including Pi sessions, workspaces and review bundles. Use fresh, separate
XDG state **and data** directories for the new runtime. Do not point the
new registry at old artifact storage: reconciliation can remove bundles
whose creators are no longer registered. Old sessions, agent IDs, boards,
receipts and publications do not appear in the fresh registry. To roll back,
quiesce again and use the old binary with its matching old directories.
Do not interchange registry files or copy SQLite files over a running daemon.

An ordinary `demi daemon restart` interrupts headless work. A stable interactive attachment can remain in zmx. Reopen clients and explicitly resume the headless agents you want to continue; don't reissue the interrupted prompt blindly.

Do not let a short-lived `systemd-run` helper auto-start demid: service teardown can kill both the daemon and its guards. Run foreground `demi daemon` in a dedicated service or durable owner terminal instead.

If cleanup of an **interrupted headless Pi** is unproved, use the TUI’s selected-agent Resume or `demi agent resume <agent>`. With the original lock held, Demi checks the registered launch and session. New guards record the actual Pi PID and process group before acknowledging readiness. Both must be absent: a live or reused number, a permission error, an attach handoff, or a mismatched record retains the fence. Recovery checks the boot identity and (on Linux) PID namespace before interpreting PID numbers. If the kernel identity cannot be read, recovery refuses. It only probes groups for the standard direct `pi` command, not custom command prefixes. The `pi` executable must be the writer, not a wrapper handing the session to a detached daemon. No process listing, title, signal delivery, or session copy is involved. Successful recovery leaves an audited `group-gone` proof, not a fabricated exit status.

Older launches and a guard killed before publishing its group may have no witness. In that case ordinary Resume **cannot establish absence**. Only an independently verified, backed-up offline cutover may supply an owner attestation bound to the agent, generation, registered session and original lock identity. Targeted Resume distinguishes that evidence as `owner-verified-stopped`; there is no force command. If there is any uncertainty about whether the original writer survived, leave it fenced. Do not move state into a different PID namespace or copy an attestation between runtimes. Startup, sends, resume-all, agent clients, attach and destructive operations never initiate repair.

For a **breaking protocol or writer-lifecycle upgrade**, first use the **old** runtime to leave attachments and stop all live writers, including directors. Quit Pi rather than detaching. Stop the old daemon with `demi daemon stop` and verify no old writers remain before replacing the binary. In particular, stopping a shim-based daemon alone does not retire its shims. Back up durable state before the cutover. Do not do a rolling restart across this boundary: surviving Pi processes won't reload the embedded bridge, and an older build may not honor a newer writer fence. Quiesce and prove cleanup before rollback as well; do not delete a lock or proof file to force a start.

Protocol 9 refuses older clients and bridges. For an individual read choice, use `chat.state` and `chat.setBlockSeen`, not the removed `project.leadReplies` or `project.setLeadReplySeen`. Pass the exact block’s returned link ID as `leadReceipt` if present; a changed link requires a new read and a new owner choice. `project.leadReplyHistory` is the paged audit; `project.newLeadReplies` lists lead IDs with New items; `project.seeLeadReplies` is only for eligible, fully displayed live-tail replies.

Protocol 8 removed the former feature-review CLI, TUI view, bridge tool and RPCs without replacement. Upgrade the daemon and CLI/TUI together and relaunch Pi with the matching embedded bridge. Remove `publish_feature_handoff` from any explicit tool selections or scripts that reference it. Any legacy `reviews.db` and its SQLite sidecars in the state directory are left untouched and unused; preserve them together in a quiesced backup if you need the old records.

## Cut a release

1. Set `[workspace.package].version` in `Cargo.toml` to the next stable version (`MAJOR.MINOR.PATCH`) and refresh `Cargo.lock`. Wait for the [release workflow](../.github/workflows/release.yml) on the PR to pass the full workspace suite on Linux x64 and to build and smoke-test all three native archives, then land the reviewed change on `dfontana/demi`'s `main`.
2. As the repository owner, confirm that `origin` is `dfontana/demi`, that `main@origin` is the reviewed release commit, and that the version hasn't already been tagged or released. Create and push only the matching lightweight tag, e.g. for version `0.0.1`:

   ```sh
   jj git fetch --remote origin
   jj log -r main@origin
   jj tag set v0.0.1 -r main@origin
   jj git push --remote origin --tag v0.0.1
   ```

3. Watch the `release` Actions run for the tag. The publish job requires the tag to point directly at the tested commit on canonical `main` history. For `v0.0.1` it also verifies the draft contains the macOS writer guard warning. Verify that the [release](https://github.com/dfontana/demi/releases) is published, not a draft or prerelease, and has exactly these assets (each contains only `demi` at the archive root):

   - `demi-x86_64-unknown-linux-gnu.tar.gz`
   - `demi-aarch64-unknown-linux-gnu.tar.gz`
   - `demi-aarch64-apple-darwin.tar.gz`

   If mise is authenticated, smoke-test the exact published version: `mise exec github:dfontana/demi@0.0.1 -- demi --version` should print `demi 0.0.1`.

This workflow publishes only on canonical owner tag pushes; PRs and manual runs just build and upload workflow artifacts. Publishing uses the same repository's workflow token, with write access only in the publish job. No custom secret is required. The repository and release downloads remain private.

Don't pre-create a release, move a release tag, or edit assets during a run. The workflow will not overwrite an existing draft or release. If a failed run left a draft, verify it belongs to that run, delete **only the draft** (keep the tag), then rerun the failed job. Fix a bad published release with a new version and tag.

The Linux artifacts use glibc because that is the native build and test environment; a static musl build and its runtime behavior (including clipboard and bundled SQLite) aren't verified. Ubuntu 24.04 is the supported prebuilt baseline; build from source on older distributions or other libc environments rather than assuming binary compatibility.

## Remove an agent or a workspace

Stop the agent and deal with children and other workspace users first. In the TUI, press Space, `o`, then `d` to open **Delete** for the selected stopped agent. The confirmation still offers keeping the workspace, forgetting it while keeping its directory, or deleting the eligible directory and cache. The CLI uses `demi agent remove`.

Inspect or preserve the work before selecting destruction:

- `demi agent remove <agent>` removes Demi's agent record and launch logs; it never deletes the harness session. By default, it also forgets and deletes an eligible creator's managed workspace and cache. Demi snapshots before deleting. If the eligible creator is parked and its checkout is stale, Delete first runs native `jj workspace update-stale` in that workspace. A failed recovery or snapshot blocks deletion and leaves the agent registered. Merge or save work before deleting; files JJ does not snapshot, including ignored build output, are not kept by Delete.
- `demi agent remove --keep-workspace <agent>` removes the record while keeping the workspace, directory and cache where retention is allowed. Removing a shared-mode agent or a joiner only removes that user; it does not dispose of another creator's workspace. Other registered users block cleanup, including when dormant; use `--keep-workspace` when retaining a co-used workspace is appropriate.
- If you keep a workspace but later want to unregister its jj working copy, wait until its other users are done, inspect or preserve its work, then run `jj workspace forget <workspace-name>` from its repository. Demi does not later delete a directory whose ownership was relinquished. The TUI's **Forget** choice keeps the directory and still requires a successful snapshot, even for a parked creator. See [cache cleanup](STORAGE.md#clean-up-safely) if you only need disk space.

Before a new turn or relaunch in an eligible managed workspace, Demi lets jj reconcile a stale working copy and continues the send or resume. This applies only to a verified Demi-owned workspace used by its creator with no other active or protected Demi users. jj may preserve unsnapshotted edits in a separate commit rather than in `@`; use `jj log -r 'divergent()'` and inspect the relevant commits if edits appear missing.

The parked creator's **Delete** does not start a session. It uses the same native stale recovery as admission, but only inside the guarded deletion. Look for separately saved edits with `jj log -- <edited-path>` in the repository. They may no longer appear in `divergent()` after JJ forgets the empty working-copy side. If Delete is refused, inspect the workspace and JJ history before retrying. Other cleanup still requires manual reconciliation with `jj workspace update-stale` in the exact workspace path.

If recovery fails at admission, the refused immediate send was not delivered; an admitted relaunch may still have held messages you can deliver with an explicit resume after fixing the failure. Demi does not retry prompts automatically or inject restore or abandon commands.

A cache warning can mean source deletion already succeeded. Inspect the message and fix the cause before retrying. Combined removal keeps the creator on a cache-deletion failure so you can retry that removal.

## Phone notifications

Optional: put the following in the config and restart the daemon. `curl` must be on the daemon's `PATH`. Subscribe to the same server and topic in the ntfy app.

```toml
[notify.ntfy]
server_url = "https://ntfy.sh"
topic = "replace-with-a-long-random-topic"
# Optional; defaults to 90. Set to 0 to always attempt eligible settlements.
settled_active_grace_seconds = 90
```

`server_url` and `topic` are required, or omit the whole section. Use an HTTP(S) server URL with no credentials, query or fragment, and a topic of 1–64 ASCII letters, digits, underscores or hyphens. Prefer HTTPS and a long unguessable topic: topics on ntfy.sh are public. For immediate delivery from a self-hosted server to iOS, see ntfy's [server-side forwarding settings](https://docs.ntfy.sh/config/#ios-instant-notifications).

Alerts are best-effort with no delivery guarantee. They send the director name and a generic status, not the question, error details or transcripts. Expect attention for a director's headless questions or failures and for successful completion when its subtree is quiet. Worker settlements by themselves do not send phone alerts. An attached director has no live question/error feed in Demi, and an attachment prevents a quiet-tree alert.

Demi skips a new `Director settled` push if the daemon sees a usable owner TUI reporting a key press or repeat, paste, click, or scroll within the last `settled_active_grace_seconds`. A TUI hands off its terminal without counting activity in the foreground editor or attached Pi. Reports are best effort; an input or disconnect that the daemon hasn't observed yet cannot change a push already attempted. Skipped alerts are not sent later. Questions, errors, and rate limits are unaffected, as are desktop alerts, the Inbox, the bell, and Pi's own notifications.

This is recent input, not focus or phone lock detection. If you lock your phone while SSH stays connected, a settlement within the remaining grace can still be skipped. Quiet reading or waiting without input counts as inactive after the grace expires. Set the grace to `0` if you'd rather receive every eligible settlement.
