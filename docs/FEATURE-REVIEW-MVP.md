# Feature review · delivery and acceptance

**Common base:** local `main` commit `811433f8419d8c33d5cfa1bb29ab5bf62d15b3e3`, jj change `yymsqnvoxnxpxtpxzmvnxxsrkzqtxmwo`. Use full commit IDs for worker dispatches, not `main`, `@`, the design branch, or a worker tip. [Design and wire contracts](FEATURE-REVIEW.md) are the start agreement; implementation delivery must reconcile any difference and report what was actually built and tested.

## Slice and ownership

| Lane | Owns (exclusive edits) | Ready when |
|---|---|---|
| A · protocol, daemon, storage | `crates/demi-protocol/src/{review.rs,daemon/method.rs,ids.rs,lib.rs}` and catalogue tests; `crates/demi-daemon/src/{review.rs,server.rs,paths.rs,daemon.rs,lib.rs,workspace.rs}` plus focused review tests | Typed owner-only calls; feature survives daemon restart/agent disappearance; exact read-only pair; valid transactional writes; review DB failure isolated from ordinary daemon use. A can build/verify storage independently of UI/CLI. |
| B · CLI and production TUI host | `crates/demi/src/{lib.rs,commands.rs,client/api.rs,host.rs,review.rs}` plus focused CLI checks; registers `review_hunk` module, does not edit its file | Owner can create/list/get/publish/record/bind and get exact manual commands; rejects malformed input; CLI and TUI host use shared typed RPCs/no write replay. B can work from DTO/host signatures without running daemon implementation. |
| C · TUI review screen | `crates/demi-tui/src/app/**`, `src/worker.rs`, `src/lib.rs` if needed, focused TUI tests | `space v`, list, detail, refresh, escape, empty/error/narrow views; independent of selected agent; no transport or process code. B supplies the host; C owns the trait defaults and local fake/test hosts in its crate. |
| D · Hunk command formatter | `crates/demi/src/review_hunk.rs` (including no-dependency checks); coordinate public signature with B | Pure formatter for explicit full pair, shell-quoted absolute workspace path and optional exact saved session ID. Emits no live lookup, service invocation or inferred diff/round; tests same-string quoting with weird filenames and stale/unbound behavior at B's CLI seam. |
| Lead · isolated assembly | Single integration workspace from the common base; compose completed, disjoint revisions; resolves integration conflicts, owns delivery docs and cross-crate acceptance in `crates/demi-it/tests/review.rs` or equivalent | One immutable candidate commit (no bookmarks unless explicitly requested); parent reports full base and candidate commit/change IDs, workspaces and paths, scoped diff and evidence/gaps. Individual lane success does not establish the integrated journey. |

Runnable contracts are in [design](FEATURE-REVIEW.md#frozen-interface-for-worker-start). Solve conflicts at the seams rather than multiple workers writing shared files. No shared Cargo targets or live build/cache state. Assemble only in the lead's isolated workspace; don't move `main`, rewrite any owner's workspace, push or land. Multi-director is a separately reviewable docs-only proposal; it adds no MVP code.

## CLI handoff and owner acceptance script

Public CLI target spelling (`get`, not `show`, is what help/docs should teach; an alias is fine). The assembly runbook must reflect actual subcommands/flags if implementation differs. Values are examples; start with a disposable jj repo and temporary HOME/XDG/runtime before any repo with real work.

```sh
demi review create --repo-dir "$REPO" 'Token refresh'  # returns FEATURE
# BASE and TIP are full already-snapshotted distinct commit IDs, not change IDs.
demi review publish "$FEATURE" --base "$BASE" --tip "$TIP" --summary 'Retry waits on the first refresh.'
demi review record decision "$FEATURE" 'Can a refresh retry cross an account switch?'  # returns ITEM or find in get
demi review record blocker "$FEATURE" 'Cover sign-out while refresh is in flight.'
demi review record evidence "$FEATURE" --round 1 --tip "$TIP" --label 'CLI smoke' --outcome pass --detail 'Fake Pi, temp HOME, 5 cases.'
demi review record evidence "$FEATURE" --round 1 --tip "$TIP" --label 'Mac terminal' --outcome gap --detail 'No Mac was available.'
demi review list
demi review get "$FEATURE"
demi review hunk "$FEATURE"  # prints commands; owner opens Hunk in their terminal
# Check the Hunk window/session ID using installed Hunk CLI (owner-run).
demi review bind "$FEATURE" --session-id "$SESSION"
demi review record resolve-decision "$FEATURE" "$ITEM" 'No: account switches cancel the retry.'
demi review record approval "$FEATURE" --round 1 --tip "$TIP" --outcome approve --text 'Reviewed these exact endpoints.'
# Keep Hunk open; choose the next immutable tip already in jj.
demi review publish "$FEATURE" --base "$BASE" --tip "$TIP2" --summary 'r2 covers cancel on account switch.'
demi review get "$FEATURE" --round 1
demi review hunk "$FEATURE"  # shows r2's exact pair to reload the same live window manually
```

`create` can default to current working directory; use an explicit stable workspace for the runbook. `publish` may get the current round immediately before sending `expectedRound` (guards concurrent publish during that request, not editing against a previously displayed round). If no historical `hunk --round` flag ships, read the archived pair from `get --round` and put those exact IDs into the manual Hunk command; don't claim that Hunk is on the selected round until the owner has verified it.

**30-second script.** Close Demi and reopen (plus a daemon restart in temporary fake state, not a real service during development). Without choosing or starting any worker, press `space v`, Enter the feature, and time the read: what changed in r2, is any decision pending, what blocks the work, what evidence belongs to r2, and is r2 approved? Expect r2 changed summary and file count, resolved decision, open blocker, no current evidence, not approved. CLI `get --round 1` should show r1's pass/gap/approval. Check `r` refresh on a second client and an outdated cached overlay; Escape returns to unchanged pane/draft. Owner real-terminal check: keep the same Hunk window for r1/r2, add an inline note and navigate via exact ID; observe behavior of an unchanged vs changed note anchor instead of assuming persistence. Close Hunk and verify the review remains usable, with “saved, not verified” guidance; intentionally open a new Hunk window and rebind. Try Linux terminal and, when available, a real Mac. All landing remains manual and outside these commands.

## Verification matrix and gates

| Check | Focused candidate evidence to collect |
|---|---|
| Contract/auth | Rust serde JSON naming and tag tests, method catalogue count/handlers, old `hello` without `review.v1`, denied bridge/MCP/inherited CLI before any storage/jj effects. No bridge generated artifact delta. |
| Store, restart, isolation | Fresh and reopened review DB; two same-title features in one repo, unresolved and resolved items persist, kind/ID namespace validation; shutdown/restart isolated demid; removing a fake agent or forgetting its workspace leaves feature readable and usable. Bad schema/corruption refuses review without recreating the DB or failing unrelated commands. Concurrent publishers with same expected round insert exactly one; no round on validation failure; stale approve/withdraw and wrong evidence tip rejected. Make a round reusing the same tip with another base; show evidence/approval stays isolated. Fake a lost reply and inspect persisted state without retry. |
| jj | Use disposable Git-backed jj (colocated and non-colocated if feasible); dirty working copy stays unchanged, no new revisions/ops/refs; refs and a workspace path can move independently; no tolerating unpinned input, wrong repo, unresolved root or conflicts; `base … tip` endpoints read in this order. Exact empty tree diff vs no round; pair nonancestor case. Stored metadata readable after path disappears and publish rejects it. Avoid comparing a full log of the owner's workspace. |
| CLI/formatter | Exact output of archived/current reads, required operands and stale error guidance; spaces/apostrophe path and ID quoting; no shell invocation, no ambiguous repo fallback, no success claim from saved ID; amount of evidence shown and history clearly labeled. `hunk` absent still prints a usable plan, not a successful open. |
| TUI | Scripted fake host + narrow/wide view: loading/empty/error/stale/missing-feature; cached old result ignored when fast switching or leaving; separate headings/counts/badges, no evidence ≠ pass, gap ≠ blocker, approval on latest only. Popup does not swallow the next normal keystroke after exit; draft, inbox and selection survive. PTY smoke for actual keyboard and rendering if possible. |
| Journey + independent review | After targeted checks, independent adversarial review of persistence/RPC, pinning, quoting and UI state; run the owner path above with the fake harness or no agents and disposable repos. Take one small fixed diff with obvious base-vs-tip changes. Record actual build/result or blocker, not test file presence. Owner's real-terminal Hunk/macOS checks remain a separate gate. |

Use only focused tests compatible with restrictions: no installs, remote/network fetch, real Demi/Hunk services, live caches, or whole-workspace tests for this delivery. If usable offline dependencies aren't available without touching the owner's state, stop before building and record the failed prerequisite, narrower checks run, and exact commands to run later. A targeted Rust test that cannot compile is not an acceptance pass; a formatter test is not a Hunk integration test.

**Design-stage evidence only.** Read applicable repo guidance and production code at the full base above. Local `hunk --version` is `0.25.0`; help lists two-endpoint `diff`, while reload help abbreviates to a single `[ref]`, and the installed review skill documents exact ID, `--source`, inspect/navigation/notes, and daemon mismatch handling. Parallel local scout reported two-endpoint reload support and no durable live-session restore API. Designer did not execute Hunk UI or session operations. Read-only local jj `0.47.1-d16ee1fc88a72c54142241b079a34bbf3b033bc0` confirmed `diff --from ID --to ID -T 'status ++ "\n"'` and `log`'s `commit_id`/`conflict` template on docs commits. No build, PTY, end-to-end runtime or macOS validation from design; no live state/cache modified.

## Candidate evidence

- Scoped `rustfmt --check` on changed Rust files; standalone Hunk-command formatter tests (5/5) with Rust 1.96.1. This checks exact command text, quoting and optional advisory inspection/reload, not Hunk runtime behavior.
- Disposable Git-backed jj checks: exact endpoints, changed-path count including a newline in a filename, zero changed paths, no snapshot of pending edits, and a linked workspace sharing the owning store. These exercise the jj commands and layout, not the running Demi integration.
- Extracted production DDL opened in disposable SQLite: historical rows persisted across reopen, an orphan round reference was refused, and four first opens shared one serialized initialization in a SQL-level reproduction. This does not execute the Rust storage API.
- Two independent Luna source reviews covered the owner journey and implementation. Follow-ups reject lossy paths and option-like Hunk IDs, print inspection before manual reload, invalidate stale detail responses, clarify unverified approval, and serialize first-open schema checks.
- An approved local dependency seed, copied into a fresh Cargo home, supplied the locked `helix-core` checkout. Rust 1.96.1 with a fresh isolated target: `cargo build -p demi --locked --offline` passed; protocol catalogue tests (3) and filtered `review` library tests in demi (6), daemon (9), protocol (1) and TUI (6, one matching unrelated name) passed. Validation caught and fixed two host result signatures and swapped SQL evidence label/outcome bindings.
- A disposable Linux jj repo and daemon, with no agents or live services, passed the two-round CLI journey: restart persistence, historical evidence/approval, stale approval write refusal, exact advisory Hunk plans, detach, and unchanged jj working copy. Automated PTY checks at 55 and 110 columns opened `space v` without an agent, showed round 2 detail, and returned to the list with Escape. Owner terminal dogfood, real Hunk behavior, and macOS remain unrun. A saved Hunk ID is not proof that a window exists or shows the pinned pair.

## Documentation and future work

- **Candidate docs:** keep release/current state in `STATUS.md` (“built in isolated candidate,” “not installed,” next owner test; record verification gaps and date), not a history dump. Update `docs/ROADMAP.md` with exactly delivered MVP scope and what's next. Cross-link stable behavior from `docs/DESIGN.md` to the review design, labeling deviations from this proposed contract or editing it to match; no two conflicting normative definitions. Record Hunk facts/exact supported version, command and observation provenance in `docs/REFERENCE.md`. Put a concise disposable-repo and owner real-terminal walk-through into `docs/DOGFOOD.md`. The candidate's confirmation notes can link `FEATURE-REVIEW-MVP.md` for requirements; do not convert unmet matrix rows into passes. Keep `SCOPE.md` no-landing boundary; no unresolved owner preference is assumed decided.
- **After a usable MVP:** owner pick, in order of observed friction: feature lifecycle/archive and safe workspace relocation, receipt/provenance shortcuts or scoped agent proposal intake, explicit Hunk session verification/launch where the local interface justifies it, and review links to durable logs or items if useful. Evaluate archival policy for old pinned commits before introducing any keepalive refs or cached patches. Remote hosts, multi-director linking/ownership, note import/export and review navigation extras need their own design; multi-director remains an [unscheduled roadmap item](ROADMAP.md#multi-director-mode-proposed-unscheduled).
- **Not now:** no inline Demi diff, automatic Hunk launch/reload/restart or note synchronization/reanchor, no automatic checks and no evidence-to-blocker conversion, no agent approval or landing automation. A new round does not auto-reopen, retarget or mark anything verified merely because it has the same text, tip, or author.
