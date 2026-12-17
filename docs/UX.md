# Demi UX guidance

Use this when deciding what the owner should see, what a key should do,
and whether a change is ready to show. Start with the owner's current goal.
The [owner guide](../README.md#a-typical-session) describes shipped workflows.
The [Project Desk reference](project-desk/README.md) includes proposals and
historical captures. Check the built interface before claiming how it behaves.

## Current conventions

These examples come from Demi today. They are starting points for review,
not personal preferences inferred from the code.

| Question | What to look for | Why it matters |
| --- | --- | --- |
| Who will receive my input? | Check the recipient and handler before typing, after navigating, and on return. A draft belongs to its conversation. | Reading a different project must not redirect a message. |
| What needs my attention? | Keep progress in Updates, decisions in Inbox, and local diagnostics in Issues. Opening an excerpt leaves progress pending until acknowledgment. | The owner can inspect a situation without changing it. |
| What will this key do? | Match the visible hint to the working key. Routine navigation should be immediate. For a consequential action, show the target, effect and way back before commitment. | A fast keyboard path should still make its consequences clear. |
| What survives a narrow screen? | Keep the target, current state and next action legible. Let the owner reach long details without losing context. | A clipped name or hidden action can change which project the owner believes they are controlling. |

## Examples to compare

- **Updates.** With two pending projects, opening one excerpt should give
  enough context to choose whether to acknowledge it. After acknowledging
  just that one, check which project is selected and which remains pending.
  A smaller count alone cannot establish that the right item was cleared.
- **Quit.** Compare a clean exit with leaving an unsent draft. The latter
  should identify what would be lost and let the owner back out with the
  draft intact. See the [session walkthrough](../README.md#a-typical-session).

For layout changes compare the same content at 120×24 and 54×28 (columns ×
rows). Use 40×22 for tight layouts. These are [reference sizes](project-desk/gallery.json).
Record actual dimensions and distinguish a reference rendering from a PTY run.

## Owner preferences

Add a preference here when the owner states a general rule or feedback
clearly applies beyond the current example. Start with the decision, then
give its scope, rationale and a concrete example or counterexample. Link
stable repository examples where useful. Leave unknown reasons open.

Keep this section short. Merge duplicates, revise advice the owner changes,
and leave uncertain interpretations in the review for discussion. A request
to shorten one label alone says nothing about labels everywhere. Keep private
feedback, temporary review URLs and chronological logs out of this file.
