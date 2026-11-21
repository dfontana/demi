# Feature review · MVP candidate contract

**Intent:** return tomorrow and see in 30 seconds what changed, what needs a decision, and what was verified. A feature is a durable owner-defined subject, not an agent, transcript, workspace registration, branch, or moving tip. Hunk is where people and agents read and discuss the diff; Demi is where review state is recorded and recovered. No patch is embedded in the Demi TUI, RPC replies, agent transcript, or review database.

The implementation starts from local `main` commit `811433f8419d8c33d5cfa1bb29ab5bf62d15b3e3` (jj change `yymsqnvoxnxpxtpxzmvnxxsrkzqtxmwo`). This is the common worker base, not the design revision. See [MVP delivery plan](FEATURE-REVIEW-MVP.md).

## Frozen interface for worker start

Wire type names below are Rust names; struct fields on the wire are `camelCase`, enum variants and tagged kinds `snake_case`. Use `FeatureId` and `ReviewItemId` ULID string newtypes in `demi_protocol::ids` and existing `Timestamp` (Unix ms); `RoundNo = u32` (starts at 1); `CommitId` is a lowercase full 40-hex string (MVP jj Git backend). Inputs with exact IDs do not take aliases or prefixes. `?` is an optional field; nullable fields can use serde's usual omitted-or-null read convention. Use deny-unknown-fields on write payloads; fail validation before writing anything. No method sends diff text.

| Catalogue constant / RPC | Parameters → result |
|---|---|
| `REVIEW_LIST` / `review.list` | `Empty` → `Vec<ReviewSummary>` |
| `REVIEW_GET` / `review.get` | `ReviewGetParams { featureId, round? }` → `ReviewDetail` |
| `REVIEW_CREATE` / `review.create` | `ReviewCreateParams { repoDir, title }` → `ReviewSummary` |
| `REVIEW_PUBLISH` / `review.publish` | `ReviewPublishParams { featureId, expectedRound, base, tip, summary }` → `ReviewRound`; `expectedRound: Option<RoundNo>` (`null` for the first round) |
| `REVIEW_RECORD` / `review.record` | `ReviewRecordParams { featureId, entry: ReviewRecord }` → `ReviewDetail` (current round, as after write) |
| `REVIEW_BIND` / `review.bind` | `ReviewBindParams { featureId, sessionId }` → `ReviewSummary`; `sessionId: Option<String>` (`null` detaches binding only) |

```text
ReviewSummary { featureId, title, workspaceRoot, updatedAt,
                currentRound?: ReviewRound, pendingDecisions: u32, openBlockers: u32,
                currentEvidence: EvidenceCounts, currentApproval?: Approval, hunkSessionId?: String }
ReviewDetail  { feature: ReviewSummary, rounds: Vec<ReviewRound>,
                selectedRound?: ReviewRound, decisions: Vec<ReviewItem>, blockers: Vec<ReviewItem>,
                evidence: Vec<Evidence>, approval?: Approval }
ReviewRound   { round: RoundNo, base: CommitId, tip: CommitId, summary, publishedAt,
                filesChanged: u32 }
EvidenceCounts { pass: u32, fail: u32, gap: u32 }
ReviewItem    { itemId: ReviewItemId, text, openedAt, openedRound?: RoundNo, resolution?: Resolution }
Resolution    { text, at, round?: RoundNo }
Evidence      { itemId: ReviewItemId, round: RoundNo, tip: CommitId, label, outcome: pass|fail|gap,
                detail, at }
Approval      { round: RoundNo, tip: CommitId, outcome: approve|withdraw, text, at }

ReviewRecord  # serde(tag = "kind"), fields at same object level as kind
  decision_open { text }
  decision_resolve { itemId, text }
  blocker_open { text }
  blocker_resolve { itemId, text }
  evidence { round, tip, label, outcome: pass|fail|gap, detail }
  approval { round, tip, outcome: approve|withdraw, text }
```

`ReviewGetParams.round` omitted selects latest; explicitly selecting a nonexistent round refuses. A feature with no rounds has empty selected-round data. Summary always reflects the latest round even while reviewing an older one. List sorts by `updatedAt` descending, then feature ID; `rounds` largest round first; items open first then most recently opened, evidence most recently recorded first (stable tie by ID). `currentApproval` and `approval` are the most recent explicit event (including withdrawal); absent means not approved. `ReviewRecord` result always selects latest; to see historical evidence after recording it, `get` that round. No data from a selected historical round is substituted into the current summary. Example request:

```json
{"jsonrpc":"2.0","id":4,"method":"review.record","params":{"featureId":"01ARZ3NDEKTSV4RRFFQ69G5FAV","entry":{"kind":"evidence","round":2,"tip":"811433f8419d8c33d5cfa1bb29ab5bf62d15b3e3","label":"CLI smoke","outcome":"gap","detail":"No macOS terminal available; exact round has not been tried on a Mac."}}}
```

**Access and compatibility.** All six methods are owner-intent only: successful hello with `client: cli|tui` and no bound `AgentId`. Reject bridge, MCP and inherited CLI identities in `server.rs` before any jj or database effects. This is same-user product policy, not a sandbox or an ACL against the same Unix user. Agents submit reports in existing messages/Hunk; the owner promotes durable notes or evidence using the CLI. Do not widen subtree reach, add bridge methods or generate TS/schema changes. Additive capability `review.v1` in hello, protocol remains 5; unsupported clients/daemons retain existing features. Rust DTOs in `demi-protocol/src/review.rs` derive the JSON Schema traits needed by `daemon/method.rs`'s catalogue even though they are not in `BRIDGE_METHODS`. Rust CLI and TUI host use `client/api.rs` typed calls (`review_list`, `review_get`, `review_create`, `review_publish`, `review_record`, `review_bind`). `INVALID_PARAMS` for malformed/invalid data; `REFUSED` for missing feature/round, stale publish, unauthorized caller, repository failure, product-rule refusal or storage failure, with an actionable message. No automatic replay on timeout or socket loss; use `demi review get <feature>` (or `demi review list` after an ambiguous create) to check before retrying a write.

**Embedding contract.** In `demi_tui::Host`, `fn review_list(&mut self) -> Result<Vec<ReviewSummary>, String>` and `fn review_get(&mut self, params: ReviewGetParams) -> Result<ReviewDetail, String>`; default methods can return “Feature review unavailable” so existing fake hosts need not implement it. `demi::host::TuiHost` implements them through the typed client; UI owns `Work`/`Completion` and generation tokens. `space v` is global from Normal/agent focus (same leader rules as existing UI); opens the review list regardless of selected agent. `Enter` reads selected detail; `r` refreshes without changing choice if it still exists; `Esc` returns to list or previously focused pane; arrows/`j`/`k` navigate or scroll. Historical details are CLI-only in MVP; display the number of rounds and the exact history command. No new event feed, no periodic poll, no transcript/inbox integration, no mutations on TUI keys. Nothing calls Hunk from a UI render or daemon task.

## The owner flow

1. Start one feature with a short title and a stable checkout of its jj repo, usually the owner's main workspace, not a disposable worker workspace. Several features can share a repo and several workers can work on one feature. Demi does not assign workers, infer grouping from branch names, or automatically create a feature from a transcript.
2. Publish a round after picking a full `base` and `tip` already present in jj. State what changed in a one- or two-sentence publish summary, including what is different from the previous review round when applicable. The file count describes `base → tip`, **not** the difference between rounds. Running workers may continue writing: they cannot change what a recorded pair means. If the desired edits aren't in a revision yet, ask the worker to publish/snapshot them in its own workspace; Demi review does not checkpoint.
3. Open Hunk once and collaborate there using its existing `hunk session` workflow. Record questions of intent or trade-off as decisions, defects that stop the work as blockers, and explicit checks or omissions as evidence. Only bring actionable conclusions into Demi; no wholesale Hunk notes/transcript ingestion. Keep the window open over multiple rounds. Reload the pair explicitly when ready to review it, not on every worker settle or new publication.
4. Tomorrow: `space v`, choose the feature, and read the top of its detail. Read older rounds via CLI when comparing progress. Look at the latest round's approval and recorded evidence only; if the window is still showing last night's round, select the correct owner-run Hunk command. Approval does not alter any repository, tell an agent to land, or mark a feature done.

```text
Feature reviews                           j/k select  Enter open  r refresh  Esc back
> Token refresh            r2   1 decision · 1 blocker     1 pass · 1 gap  Not approved
  Terminal visuals         r4   0 decisions · 0 blockers   No evidence      Approved r4
  Mac packaging             —   0 decisions · 0 blockers   No round

Token refresh · r2          a01b2c3d… → 941bf224… · 6 files · 16:18 · Not approved
Changed: Retry waits for the first refresh to finish. r2 adds cancellation coverage.
Decisions (1 pending)   Choose whether refresh retries can cross account switches.
Blockers (1 open)       Add deterministic coverage for signing out during refresh.
Evidence · r2           PASS  CLI smoke · temp HOME, fake Pi, 5 cases
                        GAP   Real-Mac terminal check · no Mac was available
Hunk · saved session (unverified) · use demi review hunk <id>; 2 rounds in history
```

At narrow widths stack the summary and the three labeled sections; counts and current approval stay visible before long details. Use text badges (not color alone); clip long rows without truncating stored data. No-round is distinct from zero changes and from “no evidence for rN.” Show pending then resolved items, with scroll for history. A list/detail `r` request replaces data only if its screen/feature/generation still matches. If refresh fails, leave prior data marked stale with retry; do not reuse the previous feature's detail under a different title. Do not corrupt the underlying pane's selected agent, input draft, or pending requests; handle resize and Escape even while the RPC worker is busy. Terminal-bound text is literal (no control sequences, raw markdown, or link opening). Read the counts/badges before a long narrative; full IDs, times and details are always available via CLI.

## Persistence and invariants

**Durable owner data.** `demid` is the only writer. Separate `Paths::review_db()` at `$XDG_STATE_HOME/demi/reviews.db` in the existing private state directory, using the bundled `rusqlite`, foreign keys, its own schema version (1), and SQLite transactions. Do not put owner review data under cache, in per-agent logs, in Hunk, or in the rebuildable `demi.db` (its current unknown-version policy renames it aside and starts over). Review DB open/version/decode failure is reported by review calls; no automatic reset, rename, deletion, migration or silent omission, and unrelated Demi use continues. Back up/restore as a database using a consistent SQLite backup/offline copy; include WAL state if applicable, not just a running writer's main database file. The DB is the sole durable copy of owner review records; user notes only in Hunk have Hunk's own lifecycle.

A normalization target (physical SQL layout may differ, semantics may not):

- Feature: ID, title, canonical owning jj repo identity, canonical launch workspace root, created/updated time, optional external Hunk session ID. No foreign key to `agents`, `workspaces`, `launches`, `requests` or transcript IDs. Title need not be unique, identity is the ULID; the repo identity is not a uniqueness key for features. No automatic deletion, archive, import/export or rename/relocation command in MVP.
- Round: (`feature_id`, `round`) primary key, immutable full `base` and `tip`, summary and `files_changed`, `published_at`. Latest is greatest round number. Both IDs belong to the feature's recorded repo identity. There are no mutable “latest” commit aliases in stored evidence. A separate diff cache/revision keepalive is not written. Keep rounds after any rewrite. If old commits are garbage-collected, history and evidence remain readable but the diff is unavailable; never re-resolve a change ID to a new commit. Return actions, not surprises: pick a reachable pair for a new round, or recover the old commits manually outside Demi.
- Decision/blocker: same physical table or separate tables; row includes feature ID, kind, item ID, open text/time, optional round at open and optional owner resolution text/time/round. They persist across round changes until an explicit same-kind resolution. They can be opened or resolved before the first round. A re-open is a new item in MVP; same-kind resolve on a closed item refuses instead of rewriting it. Wrong feature/kind/ID refuses; no effects on the other feature or item.
- Evidence: append-only records with exact `(feature_id, round, tip)`, explicit result and human-readable provenance. `pass`/`fail` means someone ran the named check against this round; `gap` means explicitly not run or not verifiable. `label` is not a key: retries append a new row rather than hiding a previous outcome; counts are **record counts**, not the number of passing suites. Empty means “no evidence recorded,” not “all verified” and not a synthesized gap row. Require `detail` containing command/environment/result or why unavailable (and, if useful, a local reference); record reported evidence honestly, Demi does not authenticate/build/run it. Do not infer evidence from tool exits, transcript claims, Hunk notes, detached logs, inherited approval, identical diffs or a previous tip. Exact historical evidence may be added to an explicitly selected stored round and will not affect current counts. Different pair reusing one tip still requires its own round number and its own explicit evidence.
- Approval: append-only owner `approve` or `withdraw` with reason, exact current round and tip. A withdrawal requires an active approval for that round, and repeated `approve` on active approval refuses. Historical approval is always readable and never effective on a later round. Require exact displayed current round and tip; stale approval cannot inadvertently approve a different revision. Do not derive readiness, add or close blockers, or auto-revoke on evidence changes. Show open blockers and pending decisions independently even alongside approval: approval is an owner statement, not a green-light summary or permission to integrate. An owner can explicitly withdraw and explain why.

**Mutation boundary.** Validate cheap inputs before I/O; validate repo/commits for publish outside the SQLite lock. In the write transaction, compare `expectedRound` against the latest round (null/omitted means first round), allocate its successor or refuse a stale writer, atomically insert and update `updatedAt`. Use the same transaction for guarded item resolutions, approval exact-round checks, and reads forming that write's response; validate a coherent snapshot for read-only get/list. The latest pair must differ from the previous round (send more evidence instead of re-publishing the same pair); a past pair may recur and gets a new number, not its old approval/evidence. Roll back failures; no retry middleware. Reads do not touch `updatedAt`; mutations do, including explicit Hunk binding updates. A stale publisher rereads, rechecks endpoints and explicitly retries, not `--force`. An ambiguous disconnect has an unknown outcome until reread. Keep local sizing simple: validate nonblank trimmed title (≤120 UTF-8 bytes), round summary and evidence label (≤512 and ≤120 bytes respectively), and each body/detail/resolution (≤4 KiB); reject invalid UTF-8 paths, NUL, ESC and control characters except newline/tab in multiline bodies. Round numbers >0; time and IDs come from the server. Personal-scale read API returns metadata history without paging; owner scale/performance is an explicit MVP limit. Never include logs or secrets verbatim as evidence.

## jj pinning and Hunk handoff

**Demi repository operations are read-only.** The `repoDir` RPC takes an absolute path; CLI may accept a relative path but resolves it against its own cwd before sending it. Use the existing `workspace::Jj` fixed flags (including `snapshot.auto-update-stale=false`) and `--ignore-working-copy` on every jj query; use `jj root`, canonicalize its result, and reuse the `.jj/repo` pointer/canonical owning-root logic from `workspace.rs` for identity. Verify Git backend (e.g. `jj git root` read-only); a Git-only directory or non-Git-backed jj is out of MVP. Workflow uses the recorded stable workspace root for all future publishes; recheck identity before publish, reject a deleted/moved/replaced checkout rather than follow another repo. Path-derived identity cannot detect replacement at exactly the same canonical store path; explicit hash validation prevents silently accepting another pair, but this is not a provenance guarantee. The feature stays visible even if repo and all its workers disappear. Keep normal workspace create/forget/stale-probe behavior separate; review neither drives nor blocks it.

Publish requires two different explicit lowercase full Git-backend commit IDs; reject the virtual all-zero root, a missing endpoint, an ID not resolving to itself, or an endpoint with jj conflicts. Resolve with a read-only `jj log --no-graph -r '<id>' -T 'commit_id ++ " " ++ conflict ++ "\\n"'`; names, change IDs, prefixes, `@`, shell and revset syntax cannot enter this input. Do not require base to be an ancestor (an explicit pair may compare rebases or separate branches); do not replace it with a merge base. Count changed paths with `jj diff --from <base> --to <tip> -T 'status ++ "\\n"'` (one record per diff entry, independent of unusual filenames). Zero is allowed for different commits with the same tree; UI distinguishes “0 files” from “no round.” Path or commit errors do not alter current round or Hunk binding. No `jj new`, bookmark writes, snapshots, stale updates, land, or agent calls. Any potentially slow jj work runs off the async server loop; no SQLite write lock held while running jj or contacting a terminal.

**Hunk 0.25.0, external by design.** Local help lists `hunk diff <from> <to>`, session inspection and explicit `session reload`; the local scout reported a two-endpoint reload and no API to restore a closed live-session ID. The build's reload help uses a single `[ref]` shorthand, so preserve syntax and verification limits in [delivery evidence](FEATURE-REVIEW-MVP.md). MVP prints commands, never starts/restarts a Hunk process, changes Hunk config, reads its cache, contacts a daemon, delivers a Hunk note, or interprets loaded content. `hunkSessionId` is only a saved address, not a proof of source, available window or current round. Session IDs are opaque case-sensitive nonempty strings, at most 256 UTF-8 bytes, with no whitespace, control characters, or leading dash; no repo-based auto-selection. Bind/unbind is explicit, does not change an already-open window and never clears notes. Avoid sharing one Hunk window between features even if they use the same repo; the owner can rebind manually, and Demi has no lease on the window. Record the binding from `hunk session list --json` / `hunk session get <session-id> --json` after checking it's the intended window, not an ambiguous repo match. A client may independently use the installed Hunk review skill to navigate/comment/highlight against that exact session ID after verifying the displayed content.

Owner-run commands shown by `demi review hunk <feature> [--round N]`, with separately labeled **open** and (if bound) **reload saved window** actions. Print selected round number, full pair and working directory; shell-quote every external argv value and path (POSIX single-quote escaping), never pass a shell string to an executor. Substitute only the stored validated values:

```sh
# Open from the recorded jj workspace in the owner's terminal (no --watch).
cd '<workspace root>' && hunk diff '<full base>' '<full tip>'

# Once bound: inspect the exact window, then deliberately load the selected pair.
hunk session get '<session id>' --json
cd '<workspace root>' && hunk session reload '<session id>' --source '<workspace root>' -- diff '<full base>' '<full tip>'
```

Review only once the Hunk window shows the intended repo/pair; `get` is inspection guidance, not a Delta or integrity check that Demi can consume. No automatic reload even when publishing a round. Never fall back to `hunk diff` without both IDs, `show <tip>`, a one-ref/merge-base comparison, a working-copy diff, untracked edits, a different window, or `--watch`. Hunk missing/old/daemon mismatch, ambiguous/stale ID or unsupported reload: leave review metadata intact, use/open an owner-managed compatible window and explicitly rebind, or keep working without Hunk. A missing checkout is not repaired by the command; if the owner knows another workspace of the same store, they can manually run the exact pair there. Closing or restarting Hunk may invalidate the live destination without clearing the saved ID; do not claim restoration of window, notes, highlights, viewport or anchors. Demi's read-only jj guarantee covers Demi's own queries, not effects of a separately invoked Hunk build. Keep one window across explicit reloads when possible. Verify anchors before relying on them; promote durable questions/blockers/evidence before switching rounds. No Demi auto-reanchor or cross-round comment import.
