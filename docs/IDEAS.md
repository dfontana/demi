# Demi ideas

An idea log, not a roadmap or a commitment to build.

## Read replies in the lead's chat

Make `r` filter the current lead's scrollback to agent replies instead of opening a separate reader. Keep the normal chat renderer and widgets: Markdown, diagrams, and text selection should work as they do in chat. Give replies strong dividers and a colored marker with a text label or distinct glyph so color isn't the only cue. After a reply is marked read, fold it into a one-line summary that can be expanded again, like tool output or thinking. Leaving the filter restores the normal transcript's scroll anchor and the untouched composer draft.

**Feasibility:** A reversible view over existing rich transcript items, with read and fold presentation keyed by exact identity, looks feasible. The transcript is the primary rendering source wherever an exact source match exists. But `LeadReplyPage` lists only tracked unseen settlements by typed ID, with bounded `AgentResult` text; it isn't rich transcript history. Don't guess matches by text or confuse intermediate assistant messages with canonical completed replies. If an exact rich item can't be shown, display reliably available indexed text in the same pane and label gaps, unavailable content, or truncated excerpts explicitly. An unmatched item or a gap isn't evidence that a reply was read.

Preserve the [existing receipt rules](DESIGN.md#12-terminal-ui): in normal chat, automatic receipts still require an exact match and complete, untruncated text actually visible in the focused live tail; in the filtered view, keep an explicit mark for the exact settlement ID. Filtering, navigation, layout, and a one-line summary alone never mark anything read. Don't change delivery, claims, drafts, or history.

**Open:** Show all response history or start with unread replies? What should fold besides a newly marked reply, and should fold choices survive leaving the view or restarting? The unseen endpoint alone can't list already-read replies.

## Deferred: jump to the next unread conversation

Offer a direct way to reach the next unread conversation without drilling into Projects. First-class Reader and Inbox modes are one possibility: use the full Inbox rather than another popup, with a clear way back that preserves draft and focus. No design or key assignment yet. Scope, ordering, and wrap behavior are open. Navigation itself must not mark anything read.

## Annotate hosted artifacts in the browser

Let the owner comment on a section, text selection, or figure without changing the published artifact. In review mode, outline the selected element and attach a note to it. A `Shift+C` dock and a visible touch toggle could open a sidebar of notes; selecting one scrolls to its anchor. Support editing or deleting individual notes and **Copy all as Markdown**, with a numbered heading and quoted **Context** and **Request** for each note. The owner decides whether to paste that handoff back to an agent; nothing is sent automatically.

Start browser-local, scoped to one artifact and page, with no shared storage or cross-device sync. Republishing under the same URL can move or remove anchors. Keep a short quote or context and label detached notes rather than pinning them to the wrong content. Notes are not a durable archive; export anything that must outlive browser storage or the published artifact.

**Open:** The published payload runs in an opaque sandbox. Design anchors and selection using trusted viewer UI without granting authored scripts execution, same-origin access, or access to the catalog, comments, or clipboard. No server-side comment service or agent replies in this first idea.
