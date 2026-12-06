# Demi ideas

An idea log, not a roadmap or a commitment to build.

## Deferred: jump to the next unread conversation

Offer a direct way to reach the next unread conversation without drilling into Projects. First-class Reader and Inbox modes are one possibility: use the full Inbox rather than another popup, with a clear way back that preserves draft and focus. No design or key assignment yet. Scope, ordering, and wrap behavior are open. Navigation itself must not mark anything read.

## Deferred: review beyond an artifact’s entry

[Entry annotation](OPERATIONS.md#annotate-an-entry) deliberately starts at one named document. If there is demand for reviewing other bundled pages, use an explicit page chooser with dirty-draft protection, not navigation inside the rendition. Keep browser notes local and feedback handoff manual.

## Make dismissal clearer in Issue details

After `d` in Issue details (Space then `l`), another reminder can already be visible. The body still advertises `d`, but it won't work until a selection arrow re-arms dismissal. The guard is intentional: legacy terminals can report a held key's repeats as fresh presses.

Make the successor predictable: today it's the next reminder, or the previous one if the last was dismissed. Show whether the visible reminder is a preview or the current selection, and whether it can be dismissed. Confirm what was dismissed and show a clear empty state when none remain. Dismissing a reminder neither resolves nor retries the underlying mutation.

Could successive deliberate `d` presses work once each new target is clear and a fresh press can be distinguished from a repeat? Never let one held press dismiss multiple reminders. Where a fresh press can't be proven, make the required reselect or re-arm step and its reason explicit, with no contradictory dismiss hints.
