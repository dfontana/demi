# DMI-025 — Durable Todo/task capability

- **Phase / priority:** 3 Extensibility / P1
- **Status:** Planned
- **Depends on:** [DMI-014](done/DMI-014-client-command-event-api.md), [DMI-019](DMI-019-versioned-wit-tool-host.md), [DMI-021](DMI-021-host-neutral-ui-contract.md), [DMI-037](done/DMI-037-conversation-tree.md)
- **Design:** [ADR-0005](../decisions/0005-low-friction-tui-and-native-execution.md), [extension requirements](../research/extension-requirements.md)

## Deliver

Implement a conversation-branch/agent-scoped durable task-list capability with atomic batch changes, queryable snapshots, compact UI widget/status and explicit model-context injection only when requested. Persist host-owned data; component reload must not lose it. Conversation branches remain distinct from jj workspaces and do not restore files or external effects.

## Acceptance

- Invalid mixed batch has no partial mutation; idempotent commands and snapshots survive restart and branch navigation.
- Task/private metadata is not silently added to model context; tool output/reminders are explicit and bounded.
- UI projection handles empty/completed/long lists and cleans up across reload/disable.
- Agent/task capability obeys root/agent ACLs and does not expose another agent's tasks by ID guessing.

## How to test

Atomicity, branch/fork selection, restart/reload, ACL, output/context opt-in and widget truncation tests. Compare durable snapshot before/after invalid batch and failed component execution.
