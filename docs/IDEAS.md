# Demi ideas

An idea log, not a roadmap or a commitment to build.

## Deferred: jump to the next unread conversation

Offer a direct way to reach the next unread conversation without drilling into Projects. First-class Reader and Inbox modes are one possibility: use the full Inbox rather than another popup, with a clear way back that preserves draft and focus. No design or key assignment yet. Scope, ordering, and wrap behavior are open. Navigation itself must not mark anything read.

## Annotate hosted artifacts in the browser

Let the owner comment on a section, text selection, or figure without changing the published artifact. In review mode, outline the selected element and attach a note to it. A `Shift+C` dock and a visible touch toggle could open a sidebar of notes; selecting one scrolls to its anchor. Support editing or deleting individual notes and **Copy all as Markdown**, with a numbered heading and quoted **Context** and **Request** for each note. The owner decides whether to paste that handoff back to an agent; nothing is sent automatically.

Start browser-local, scoped to one artifact and page, with no shared storage or cross-device sync. Republishing under the same URL can move or remove anchors. Keep a short quote or context and label detached notes rather than pinning them to the wrong content. Notes are not a durable archive; export anything that must outlive browser storage or the published artifact.

**Open:** The published payload runs in an opaque sandbox. Design anchors and selection using trusted viewer UI without granting authored scripts execution, same-origin access, or access to the catalog, comments, or clipboard. No server-side comment service or agent replies in this first idea.
