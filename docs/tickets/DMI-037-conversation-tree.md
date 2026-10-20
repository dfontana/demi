# DMI-037 — Branch-aware conversation tree

- **Phase / priority:** 1 MVP redesign / P1
- **Status:** Planned
- **Depends on:** [DMI-014](done/DMI-014-client-command-event-api.md), [DMI-032](done/DMI-032-emissary-delegation-and-advisors.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [ADR-0002](../decisions/0002-durability-and-effects.md), [Architecture](../ARCHITECTURE.md)

## Deliver

Add a branch-aware transcript navigator, requested double-Escape entry gesture, and a discoverable TUI action. Preserve prior conversation branches. Editing/selecting an earlier user message creates another conversation path; selecting an existing lateral path restores that path's conversation context. Only the active path supplies normal model history; abandoned branches are not silently injected.

Branches are conversation history only. Navigation/activation does not restore or modify files, move jj revisions/workspaces, replay tools, or reverse effects. Make divergence between historical messages and current workspace state apparent. A conversation branch, worker/task, and jj workspace are distinct identities.

Browsing history does not stop or retarget work. Before activating another execution branch, wait for affected workers to finish or obtain an explicit user stop; never quietly cancel workers when opening or browsing the tree. Resolve event/result attachment and branch quiescence before activation. New workers use fresh branch-local context by default; old workers/history remain inspectable. Explicitly importing old findings retains source/task/branch provenance. Reusing a worker within the active branch remains the emissary's choice.

## Acceptance

- User can enter the tree with double Escape and a discoverable action; editor/modal Escape handling remains deterministic.
- New branches preserve their source path and laterally selected branches restore their own conversational history without injecting abandoned branches.
- Branch selection and edit do not restore filesystem/VCS state, rerun effects, or imply rollback; UI communicates the conversation-only boundary.
- Browsing history leaves workers running and attached to their original task/branch. Activation is blocked until affected workers complete or the user explicitly stops them; queued input/results are not silently redirected.
- New branch workers receive fresh context by default; imported findings carry provenance and remain distinguishable from current branch messages.
- Durable navigation survives restart and result races without cross-branch attachment or loss of known outcomes.

## How to test

Use a disposable Store and deterministic worker barriers. Test fork/edit/lateral selection, active-path provider projection, browsing during a running worker, activation blocked until finish/explicit stop, result arrival during browsing, old branch inspection, fresh worker context, provenance-preserving import, restart, and unchanged files/jj/effect ledger. Include TUI keyboard/modal Escape cases; no real workspace or provider is used.

## Non-goals

No filesystem snapshot/restore, VCS revision checkout, tool replay, effect rollback, automatic worker cancellation, automatic abandoned-branch context injection, or durable branch-to-jj mapping.
