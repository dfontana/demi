# Audit 5: product spirit, scope and roadmap

Method: I read DESIGN §1, §2, §13 and §14, OPEN-QUESTIONS, M1, STATUS, README and DOGFOOD. I built `demi` and ran DOGFOOD steps 1, 5 and 8 in a sandbox with the fake Pi (temporary HOME and `DEMI_RUNTIME_DIR`, a disposable jj 0.46 repo). For the other steps I read the code paths. The installed zmx 0.8.1, Pi 1.2.0 and jj 0.46.0 match the versions the design pins.

## 1. Verdict

M1 is a faithful, proportionate base for the product, but it is not yet the product. The non-goals held (verified):
- no provider SDK;
- no `cfg(target_os)`;
- clean crate boundaries.

The core of the product is still absent, by plan: "you talk to a director" (§2) and the director-first inbox (Q10, Q35). So M1 can't replace `/vibe`. Effort went into crash-window correctness, attach and the editor. The small glue the owner touches first is missing, and DOGFOOD has two traps.

## 2. Deviations

1. **(medium) Durability machinery outgrew §3.** DESIGN:158 says persisting intent is "the full extent of the durability machinery". The code adds all of these, each a fix for a real review finding (STATUS:104-157):
   - replay from seq 1;
   - tick records;
   - persisted stop intent;
   - five lease states with restart recovery;
   - a writer fence;
   - prompt-receipt barriers;
   - logged-hydration replay.

   Update §3, and see 6.4.
2. **(medium) The TUI polls; it doesn't subscribe.** `events.subscribe` (server.rs:131) is called only by tests. The TUI polls full `transcript.get` snapshots at up to 4 Hz (crates/demi/src/lib.rs:194-210). That's fine for M1, but the cost grows with transcript length.
3. **(low) §8 is stale.** It says there is "no `attach.end`" and that the transcript tails the file (DESIGN:537). As built, `attach.end` exists and the transcript stays frozen until exit (ATTACH.md:158-160).

## 3. Gaps

1. **(high) The `trunk()` default can create empty workspaces (verified).**
   - DOGFOOD:10 says a local `main` bookmark is enough. With only that, `trunk()` resolves to root (`000000000000`), and `resolve` accepts it (workspace.rs:144-166). The isolated workspaces held only `.git` and `.jj`.
   - The test is tautological (tests/workspace.rs:144-156), and the CLI test passes `--base` (demi-it/tests/cli.rs:229).
   - This bites if the scratch repo has no `origin` and the owner's jj config doesn't override `trunk()` (I didn't read their config).
2. **(high) Reviewing with jj shows empty changes (reproduced; auditor 3 found it too).** From the owner's repo, `jj diff -r demi-<id>@` shows 0 files until some jj command runs inside the workspace. Nothing in M1 does that: diffstat is unwired (registry.rs:551 is always `None`). DOGFOOD step 7 leads straight into it.
3. **(medium) Lifecycle glue is missing.** §2 and §13 promise create, diff and forget; only create is reachable. Also missing:
   - `agents.remove`. Names are UNIQUE (registry.rs:26) and the row is written before the workspace (daemon.rs:128-155), so a failed `--name a` blocks `a` forever.
   - Q3 log retention (no code at all).
   - Any bell or notification. It was deferred from ticket 06 to ticket 11 (M1.md:44), and ticket 11 deferred it again.
   - TUI resume.
   - Failure reasons: they appear only in `ls --json` and demid.log (agent.rs:301-304, app.rs:1830).

   STATUS:148 omits most of these.
4. **(medium) Answering from the CLI is impractical (verified).** `demi answer` needs the `<ULID>/L1/<pi id>` request id and the exact option label, em-dash included; "1" is refused (lib.rs:466-481). The TUI path is fine.
5. **(medium) DOGFOOD skips M1-tagged gap checks.**
   - Gap 3's live `/resume` or `/fork` is optional ("if you like").
   - Gap 27 (crash mid-dialog, then resume) is missing.
   - Gap 25 (closing the terminal while attached; the real zmx exit wrapper) is missing.
6. **(low) Ticket-speak in the product UI.** For example "not part of this ticket" (app.rs:596), "supported in M1" (daemon.rs:108), and a hard-coded `thinking —` (app.rs:1369).

## 4. Design stress, risks and roadmap

1. **(high) The §13 risk ranking needs updating.**
   - **New first: fake fidelity.** All 270 tests use the fake Pi and a Python fake zmx. The fake already had one fidelity bug (STATUS:129), and attach correctness now depends on Pi 1.2.0's internal RPC concurrency, read from `dist/` (ATTACH.md:128-133).
   - **Newly urgent: macOS.** C dependencies now break the Apple cross-check (STATUS:146), and CI has never run.
   - **New: lease operability.** While a lease is active, `stop`, `kill`, `resume` and `send` are refused (agent.rs:826-845). A stuck lease needs manual fence removal (ATTACH.md:96-105).
   - **Partly realized: helix-core.** It cost a C toolchain and the cross-check.
   - **Unchanged:** tui-markdown, systemd and memory. No risk is retired.
2. **(medium) Effort vs value (verified).** About 11.8k production lines (0.5k of them the fake) and 8.7k test lines, against the old system's 85k. Shim and render match their spike estimates.

   | Capability | Production lines | Test lines |
   |---|---|---|
   | Attach | ~1.1k | 1.2k |
   | Editor | 1.5k | 1.7k |
   | Daemon | 3.2k | — |
   | TUI | 2.0k | — |
   | Workspaces | 0.36k (half unreachable) | — |
   | Directors | 0 | — |

   The gesture the owner will use least (attach) got the most rigor. Workspace review and cleanup got none.
3. **(medium) The roadmap holds, with changes.**
   - M2 is right next. Put the M1 glue (3.3) at its start, rather than in M3 alongside "terminal in workspace".
   - M5 (remote) needs push subscriptions, so the TUI must move off full-snapshot polling first.
   - New §14 gaps:
     - a guard on the `trunk()` → root resolution;
     - when workspaces get snapshotted;
     - a lease escape hatch;
     - keeping the fake Pi honest (re-record its fixtures from real Pi on each version bump).

## 5. Spirit

1. **(high) Until M2, M1 is adjacent to the product.** With no director, Demi is a human-driven supervisor: a shell for `dispatch` plus a TUI that can't dispatch (`space d` is stubbed). That's two terminals, close to the orchestrator category §1 rejected, minus screen-scraping. Expect the dogfood run to test the plumbing, not to deliver daily value.
2. **(medium) Process: coherent crates, seams at integration.**
   - The adversarial reviews paid off: 38 fixes, each with a regression test.
   - Ticketing by file ownership produced integration orphans: workspace operations with no callers, and a subscribe API with no client.
   - The reviews targeted crash windows, never the user journey, so 3.1, 3.2 and 3.6 slipped through.
   - The commit `lvknmmsz`, described as "M1-10: demi-editor", contains tickets 10, 11 and 12 (47 files, +9,715 lines).
   - ATTACH.md is in a denser voice and carries stale figures (7.3).

## 6. Discussion points

1. **Base guard.** Refuse a base that resolves to `root()` with a "pass --base" error, and fix DOGFOOD:10. Recommend: yes.
2. **Wire the glue before the run:**
   - diffstat on settle, which also snapshots the workspace;
   - `workspaces.forget`;
   - `agents.remove`;
   - a bell on new requests;
   - failure reasons in the UI.

   Recommend: yes. It's small, and it removes the work-loss trap in 3.2.
3. **Lease escape hatch.** Add `demi attach --abandon` with a confirmation. Recommend: yes.
4. **Durability budget.** New crash-window machinery needs an observed failure first; otherwise "park and tell the user". Recommend: yes.
5. **Tight M2.** Bridge tools, result push and `wait` are enough to retire `/vibe`; limits, queues and MCP scoping come later. Recommend: yes.
6. **macOS CI first.** Push to a private remote so the macOS CI lane runs before the manual Mac check. Recommend: yes.

## 7. Doc-only fixes

1. README:12 says the daemon, CLI, renderer, editor and TUI are "not built yet".
2. DESIGN:9 and OPEN-QUESTIONS:55 call the Defaults unreviewed, but OPEN-QUESTIONS:72 says they were reviewed.
3. DESIGN §5:
   - its DDL lacks `attach_leases` and `stop_intent`;
   - DESIGN:281 says the config file lands "with ticket 08", but it hasn't landed.
4. ATTACH.md:136-138 cites "211 tests" and a "required shared CARGO_TARGET_DIR", which STATUS:144 says was dropped.
5. STATUS:175-176 calls fixture approval outstanding (STATUS:43 records it approved), and the `/tmp` note appears twice (:87, :122).
6. The two sections place profiles in different milestones: M1 in §2 (DESIGN:99), M2 in §13.
7. §14 gap 11 is stale. Gap 25's wrapper is now implemented but unverified.
8. DOGFOOD needs three notes:
   - run `jj st` inside the workspace before reviewing;
   - `,` and `.` need transcript focus;
   - workspaces are named `demi-<lowercase ULID>`.
