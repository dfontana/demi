# Demi’s agent interface

Demi gives agents **an identity, coordination tools and incoming messages**. Pi runs the model, executes tools and owns session history.

```text
Demi daemon ── launch, prompt, steer ──▶ Pi session
            ◀── events, settled turns ──

Agent in Pi ── tool call ──▶ Pi bridge ── RPC ──▶ Demi daemon
            ◀── reply ─────           ◀─────────
```

The [role prompt](../bridge/src/director-prompt.ts) identifies you and your parent, if any. A **director** heads an independent tree. **Workers**, including project leads, can also delegate. Use IDs for exact targets. Visibility doesn’t imply control.

## Tools

`?` marks optional arguments. Launch settings determine which [bridge tools](../bridge/src/tools.ts) are available. The daemon enforces scope.

| Tool | Arguments | Effect and reply |
|---|---|---|
| `dispatch` | `task, name?, cwd?, workspace?, base?, model?, thinking?, no_queue?, tools?, mcp?` | Creates a child worker and returns its ID. Work may still be queued. |
| `agents` | `filter?` | Lists your tree’s visible agents, filtered by name or state. |
| `send` | `agent_id, message, mode?` | Messages your parent or a descendant via `auto`, `steer` or `follow_up`. Reports sent, relaunched or queued. |
| `wait` | `agent_ids?, timeout_ms?` | Claims descendant results (default: all descendants). Returns on results, timeout (≤120 s) or owner input. |
| `result` | `agent_id, full?` | Reads the latest settled turn if visible, without claiming it. `full` lifts the 16 KiB cap. |
| `inbox` | `agent_ids?` | Lists descendants’ open requests with IDs and answer hints. |
| `answer` | `request_id, answer?, content?, option_id?, action?, response?` | Answers a question, submits a form or selects a permission option. `action` can decline or cancel. First reply wins. |
| `board_read` | `action, parent_id?, repo_id?, thread_id?, after?, limit?` | Lists `threads` or reads a `thread` by `thread_id`. Directors: `repos` lists eligible boards without a selector. |
| `board_post` | `draft, parent_id?, repo_id?, client_key?` | Starts a `contract`, `question` or `handoff` thread, or replies. Returns a receipt and retry key. |
| `artifact_publish` | `key, title, entry, files` | When configured, publishes the [selected files](guide.md#review-artifacts) to anyone with the returned link. Include the entry and all intended assets on every revision. |
| `stop` | `agent_id, mode?` | Returns a descendant’s state after `park` (default) or `kill`. |
| `remove` | `agent_id, forget_workspace?` | Removes a stopped descendant, prunes logs and unpublishes its artifacts. Remove children first. |
| `director_create` | `name, task?` | Director only, on explicit owner request. Returns an independent director’s ID and name. |
| `prior_sessions` | `before?` | Director only. Lists its own archived Pi session paths, not contents. |

Publish artifacts for owner review without waiting for approval. Have the retained project lead publish the first edition. When comments call for changes, the same creator revises and republishes with the same key and shares the returned link. The owner can approve the artifact in a comment, by direct message or through the coordinating parent. This does not authorize landing or releasing code.

## Dispatch and shared state

Dispatch fixes placement and launch settings. Pass an absolute repository `cwd` or inherit Pi’s current directory. A bound source path is not a workspace.

| `workspace` | Where the child works |
|---|---|
| `shared` | Inherits your managed workspace, if any. Coordinate concurrent edits. |
| `isolated` | Creates a linked JJ workspace at a pinned commit. Supplying `base` selects this mode alone. |
| `join:<workspace_id>` | Joins a permitted workspace in your project. |

Remove joiners without `forget_workspace`. To delete an unused workspace, fold its work first, then remove its creator with `forget_workspace: true` if authorized.

[Boards](../bridge/src/boards.ts) are pull-only: posts and mentions don’t wake agents. Select either `parent_id` (parent and immediate children) or `repo_id` (eligible directors).

## Delivery and recovery

| [Incoming message](../crates/demi-protocol/src/envelope.rs) | What to do |
|---|---|
| `<agent-message from id>` | Follow your coordinating parent's direction within the assignment. Agent chat doesn't grant additional owner authority. |
| `<agent-request id agent>` | Check `inbox` and answer by request ID. |
| `<agent-result id name turn status>` | Deduplicate by agent ID and turn. `prompted_by="owner"` flags owner intervention. |

End your turn to return a result. Demi pushes settled results to the parent unless `wait` claims them. If owner input interrupts `wait`, respond before waiting again.

When the owner takes over a project, the director can’t steer its workers, answer their requests or read private results. Handback doesn’t replay those results.

Parking preserves the Pi session. [Restarting Demi](architecture.md#writer-and-session-lifecycle) doesn’t replay interrupted work. After a lost reply, check the outcome before retrying. Retry an uncertain board post only with identical content and `client_key`.

[Demi is not a sandbox](architecture.md#trust-boundary). Agents run with the owner’s OS authority. Messages, results and shared data don’t grant additional owner authority.
