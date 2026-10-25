# Audit 2: adapters, normalized vocabulary, attach

Evidence: the listed code read in full; Pi 1.2.0 docs and `dist/` read, never launched. The adapter, protocol, fake and attach tests pass on 1.96.1. Three probes ran real zmx 0.8.1 with a private `ZMX_DIR` and dummy commands, no Pi. "Verified" means code or a probe showed it; "inferred" means reasoned from code.

## 1. Verdict

The vocabulary held up well. ACP v1 stable types covered every Pi 1.2.0 session event; I checked them against `AgentSessionEvent` in `agent-session.d.ts`. That needed five `_meta.demi` fields and no unstable features. The pure-reducer codec replays the log deterministically. The bridge is thin. The principles hold to the letter: Demi never edits session files, has one writer and never replays. Attach does what the product asks, but it is heavier than §8 and fragile in places. One edge loses a running turn, and after any attach the transcript silently switches to Pi's compacted model context.

## 2. Deviations

1. **(medium) The attach API and states differ from §5/§8.** The code uses a `force` bool, `leaseId`, `unsetEnv` and an `attach.end` call, which only reports status; §8 says there is no `attach.end`. It adds `completed` and `failed` states and names files per lease. The default wait keeps dialogs answerable rather than cancelling them as §8 says. *Better or neutral; update the docs.*
2. **(medium) A writer fence and shell wrapper go beyond §3.** §3 says intent rows plus reconcile are "the full extent of the durability machinery". The code adds an mkdir fence with PID files (`writer.rs:31-56`), a background-job `sh` wrapper (`attach.rs:191`) and a `claim_rpc` on every launch (`agent.rs:411`). After a reboot or crash, a reused PID makes the fence fail closed (`writer.rs:17,47`). Resume is then refused, and ATTACH.md tells the owner to remove the directory by hand. *Worse operationally; change the code (P2).*
3. **(medium) Hydration source.** §6 calls for a brief `--no-extensions` RPC process. Instead, every launch after any attach requests `get_messages` (`agent.rs:495`) and *replaces* the transcript (`agent.rs:1099`). Pi's `get_messages` returns `session.messages` (`rpc-mode.js:534`), which is the projected model context (`agent-session.js:577`). After compaction, older history is gone, and `hydrate.rs` drops `compactionSummary` with no marker. Agents that were never attached keep their full history from the logs, so behaviour is inconsistent. *Worse; see P3.*
4. **(low) Harness knowledge leaks out of `demi-adapters`.** Pi argv building (`attach.rs:90` `pi_plan`) and drift settlement (`attach.rs:229`) live in `demi-daemon`. The codec carries attach idle-gating (`codec.rs:178-192`). This contradicts §3's "Only `demi-adapters` knows harness wire formats". *Move it before M4.*
5. **(low) The fake drains all busy steers at once.** Pi defaults to `steeringMode: one-at-a-time` (Pi `settings.md:31`; REFERENCE [L]). *Fix the fake.*

## 3. Gaps

1. **(medium) Interrupt loses queued text.** Default V (owner-accepted) and §6 say "cleared texts go back into the input box". Nothing reads the `clear_queue` response (grep across the daemon, TUI and CLI), although `codec.rs:484` claims "the driver reads the queue". A `--force` attach loses it too.
2. **(medium) No live transcript while attached.** §8 says the transcript is tailed from the session file while attached; in the code it is frozen until exit. ATTACH.md admits this, but M1.md marks ticket 12 done and STATUS "Still not done" doesn't list it.
3. **(low) `attach.end` answers from cached state** (`agent.rs:849`), which updates on a 250 ms tick. Verified: zmx removes the session before a client attached to it returns. Inferred: after `/quit`, the CLI usually prints "lease retained… Detach with Ctrl-\" (`demi/src/attach.rs` `describe`), which misleads DOGFOOD step 6.
4. **(low) `Origin` (`meta.rs:16`) has no producer**, so the resume message renders as owner text. It cannot survive Pi hydration in any case, because Pi stores only text.
5. **(low) Missing §6 driver duties:** no 8 MiB record cap, no skipping of huge `agent_end` records, no stderr tail, and no untested-version warning (Default P).
6. **(low) Untested paths:**
   - thinking and compaction decoding, which no codec test or fixture covers;
   - the gap-27 resume of an orphan tool call, which the fake cannot reach because it never loads an existing session;
   - the bridge running inside real Pi: attach tests use a Python stand-in that writes the trace itself.

## 4. Design stress

1. **(high) A daemon restart during a default attach wait kills the running turn.** After the restart, `recovering_attach` (`agent.rs:223`) closes stdin immediately, even when the agent is busy (`agent.rs:659-667`). Pi shuts down on stdin EOF (`rpc-mode.js:639-642`). The agent ends `parked`, not `interrupted`, so no resume message is sent (`agent.rs:952`). `restart_during_release_parks_instead_of_launching_a_tui` asserts this for a busy agent. This breaks "agents survive daemon restarts" and the meaning of *wait*, and it contradicts ATTACH.md, where quitting the TUI leaves the daemon "carrying on".
2. **(medium) Pi offers no reliable idle barrier.** Pi handles commands concurrently (`void handleInputLine`), so release needs both prompt receipts and a fresh `get_state` sample. The workaround is justified, but it is inference layered on Pi, as is dialog closure, for which Pi has no event.
3. **(medium) Attach leaves no in-product way out of a stuck lease.** While a lease is active, every writer command is refused (`agent.rs:835-841`). Several fail-closed states (missing receipt, probe error, uncertain fence) can only be cleared by restarting the daemon or editing files by hand.
4. **(low) zmx details.** Demi spawns `zmx list` every 250 ms for the whole attach (`agent.rs:228`). Verified with real zmx:
   - `zmx attach` returns at once even with captured pipes, and `zmx list` exits 0 when empty, so `create` and `exists` work as written;
   - the wrapper's backgrounded child gets the PTY and the foreground process group, but inherits `SIGINT` set to ignore. Node is believed to reset this (inferred); a future harness might not.

## 5. Spirit

The jump-in flow fits §2 workflow 5: one command or key, wait for idle, the real Pi TUI, return with no replay. The vocabulary choice (owner default R) is vindicated. The bridge is about 33 lines that only record traces, with types generated from the Rust schema, which is true to §3 and §10.

Attach is over-engineered: about 900 nonblank lines, more than the whole shim (807), and ATTACH.md asks the owner to judge PID ownership. Owner-visible basics are under-delivered: no queue restore, no live attached view, history lost after compaction. Likely surprises: the turn killed by a restart during a wait (§4.1) and the "lease retained" message after quitting Pi (§3.3).

## 6. Discussion points

1. **Restart during release (§4.1).** *Recommend* that the restarted daemon keep waiting under the persisted lease (or drop the lease and leave the agent running), and never close stdin on a busy agent.
2. **Fence.** *Recommend* replacing the mkdir/PID fence and the `sh` wrapper with a small `demi` exec helper. It would hold the existing `shim.lock` flock while it runs interactive Pi and write the exit receipt. That gives one crash-safe exclusivity mechanism that PID reuse cannot fool, and no shell quoting.
3. **Hydration source.** *Recommend* Pi's `get_entries`, which "includes pre-compaction history" and has a durable `since` cursor (`rpc-commands.md:689`). Walking from the leaf would give the full branch plus compaction markers, or only the entries added while attached could be appended. Alternatively, accept the projection and document it.
4. **Stuck leases.** *Recommend* one explicit `demi attach --release <agent>`. It should refuse while a zmx session or a live fence exists, and otherwise park.
5. **Queue restore (§3.1).** *Recommend* implementing it before dogfooding, since the owner accepted it in Default V. Otherwise defer it explicitly.

## 7. Doc-only fixes

1. DESIGN §5/§8: the attach API (`force`, `leaseId`, `unsetEnv`, status-only `attach.end`, `completed`/`failed`); the zmx create command; the default wait keeping dialogs answerable; settlement takes the last *saved* start.
2. DESIGN §4: file names are `attach.<lease>.exit` and `session-trace.<lease>.jsonl`, plus `agents/<id>/writer/` and `<state>/bridge-v1/index.ts`. DESIGN §5: env adds `DEMI_RUNTIME_DIR` and `DEMI_SESSION_TRACE_OWNER`, and headless launches set `DEMI_SESSION_TRACE` empty rather than leaving it unset.
3. DESIGN §6 codec sketch: `encode` returns `Vec<String>`; `decode_input`, `expire` and `next_deadline` exist; stdin decoding is done. The §6 Hydrate row should describe the relaunch plus `get_messages`.
4. DESIGN §7: the transcript reducer lives in `demi_protocol::transcript`; "ticket 06" is stale.
5. DESIGN §8 and REFERENCE: `session_start` has no `sessionFile` field (the bridge reads `ctx.sessionManager`), and `session_shutdown` carries `targetSessionFile`.
6. ATTACH.md evidence is stale: it says "9 attach tests" (now 13), "211 workspace tests" and "required shared CARGO_TARGET_DIR", but STATUS dropped the shared target.
7. STATUS "Still not done" and M1.md ticket 12 should list the attached-transcript tailing. The comment at `codec.rs:484` is false.
8. REFERENCE says `abort` does not run queued follow-ups; Pi 1.2.0's `rpc-commands.md` says it "continues queued messages". Demi always sends `clear_queue` first, so this is harmless, but note the conflict.
