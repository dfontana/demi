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
| What needs my attention? | Keep progress in Updates, decisions in Inbox, and local diagnostics in Issues. Opening an excerpt alone leaves progress pending. | The owner can inspect a situation without changing it. |
| What will this key do? | Match the visible hint to the working key. Routine navigation should be immediate. For a consequential action, show the target, effect and way back before commitment. | A fast keyboard path should still make its consequences clear. |
| What survives a narrow screen? | Keep the target, current state and next action legible. Let the owner reach long details without losing context. | A clipped name or hidden action can change which project the owner believes they are controlling. |
| Is there a reply to read or open? | In Quiet and All, show an assistant heading only with a visible body or an intentional fold. Keep actionable links separate. | A blank streaming chunk should not move the transcript or create a keyboard or mouse target. |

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

### Fill this in when you have a screen in mind

Pick one screen you use often. Answer any prompts that matter in a sentence
or two. Replace the ellipses and skip the rest. We can use the same questions in a design interview.
A blank answer leaves the decision open.

**Start with a real task**

- Which screen am I looking at, and what am I trying to do?

  _…_

- What should I notice first, even if I glance at it for only a second?

  _…_

- What do I keep checking manually or asking an agent to change?

  _…_

**Choose what stays visible**

- Which information should always be visible? What can wait until I expand a row?

  _…_

- When space runs out on my phone, what should wrap, collapse or disappear first?

  _…_

- Which visual cues help me find focus, urgency or progress? Which feel noisy?

  _…_

**Describe the interaction**

- Which action should take a single key? When should Demi pause for confirmation?

  _…_

- Where should focus go after I act, cancel or return to the screen?

  _…_

- If something fails or is still pending, what do I need to see to recover?

  _…_

**Show what good looks like**

- A screen I want to reuse as a reference, and the detail worth keeping

  _…_

- A counterexample, what bothers me and what I would change

  _…_

- How I would tell the next version is better

  _…_

### Reusable decisions

Copy this block for each preference that should carry into future changes.
Keep screen-specific feedback scoped to that screen.

> **Prefer** …
>
> **Where this applies** …
>
> **Why** …
>
> **Example or exception** …
>
> **How to check it** …

> **Prefer** showing a fact once on the current screen. Keep the chat
> recipient and state in the header; use the composer rule for activity
> elsewhere, not another copy of the same name and state.
>
> **Where this applies** Chat, Project Desk, Overview and New project.
> Keep the full worker tree in the Desk (`Space w`) rather than maintaining
> a second activity view.
>
> **Why** Repeated labels and default-state explanations compete with the
> details that actually change.
>
> **How to check it** Compare an idle chat with a busy project at wide and
> narrow widths. Check that the target, work by others, pending decisions
> and non-default states such as an unconfirmed send are still legible.

> **Prefer** a clearly framed, opaque `?` popup that lists local shortcuts
> and points to `Space commands` once.
>
> **Where this applies** Contextual `?` help, not the Space menu, other screens,
> or what the keys and mouse do.
>
> **Why** A borderless sheet blends into a busy screen. The owner uses `?`
> for nearby shortcuts, not reminders about `i`, clicks, arrow keys or chords
> already discoverable in the Space menu. Keep `j`/`k` hints where they apply.
>
> **How to check it** Open `?` over a busy screen at all three reference sizes.
> The frame, heading and footer should stand apart from the background; `Space`
> should open its usual menu and backing out should return to the same task.

> **Prefer** clicking or tapping the visible `▸` or `▾` to expand or collapse
> the lead's entire branch in place.
>
> **Where this applies** Lead rows in the main Project Desk, including
> lightweight projects. The row body still selects the lead or opens its Overview.
>
> **Why** Reading the worker tree is separate from opening the project or
> changing where a chat draft goes.
>
> **How to check it** Tap the triangle on a selected and an unselected lead.
> Compare the branch with Right/Left: nested workers appear or disappear, the
> Desk stays open, and the chat and its draft stay unchanged. A drag or release
> after scrolling is not a tap.

> **Prefer** opening the published review directly when the owner taps an
> opted-in artifact phone notification.
>
> **Where this applies** The artifact link alert, not ordinary director alerts.
>
> **Why** The owner wants to read the review on the device receiving the notice;
> a second action button or an intermediate list adds a step.
>
> **How to check it** The default tap points to the exact review receipt URL.
> No duplicate Open button. Don't assume the client dismisses the notice.

> **Prefer** a full-page Directors list in the same style as Project Desk,
> with compact rows and a visible New director action. One tap or Enter
> opens the selected director’s existing General chat, even for the
> current director.
>
> **Where this applies** `Space g` and the director control in the header.
> Esc goes back without switching chats, including from inside Desk.
>
> **Why** Both lists support the same task of browsing before opening a
> conversation. A separate modal makes that routine navigation inconsistent.
> Choosing a director should reliably open General, not the last worker chat.
>
> **How to check it** From a descendant chat and from Desk, move the
> highlight, back out, then reselect the current director. General opens
> with its existing transcript and draft; returning to the previous chat
> restores its own draft.

> **Prefer** starting General afresh without losing the director or feeding
> it a summary. Make prior sessions discoverable on demand; don't add a
> history browser or load old text just in case.
>
> **Where this applies** The owner's `/new` in General, not project, worker
> or attached Pi composers.
>
> **Why** The owner wants a genuinely empty context while keeping the same
> projects, relationships and access to earlier work. A permanent `/new`
> hint adds noise while composing ordinary messages. Offer it in slash
> completion instead of the empty General footer.
>
> **How to check it** Confirm the named director and future deliveries
> are legible before Enter. Cancel without a
> change. On acceptance verify no unprompted turn, old chat, summary or
> automatic file list; explicit discovery should return only that director's
> existing prior session paths.

> **Prefer** keeping the full text of a clipped banner in Issues until
> dismissed, so the owner can read what didn't fit even after it expires.
>
> **Where this applies** Only in-app notices that were displayed truncated.
> Fitting banners stay temporary, including summaries with a separate receipt.
>
> **How to check it** Narrow the terminal until a banner clips. Open
> Issues with `Space l`, read the missing text and dismiss it. Redrawing
> or resizing must not bring it back.

> **Prefer** using the Project menu for Overview actions, without extra
> bindings or a footer repeating them.
>
> **Where this applies** Regular and lightweight project Overviews, not the
> top-level Desk, Updates, chats or forms.
>
> **Why** Duplicate, inconsistently labeled shortcuts compete with the
> project's actual rows and leave less room for useful facts.
>
> **How to check it** Keep Enter to open the selected row and Esc to go back.
> At narrow and wide widths, check that the Project menu offers actions for
> the exact eligible target and Overview has no matching footer or click zone.

> **Prefer** letting the selected source in New project confirm a normal
> repository choice, clear or cancel without a success banner.
>
> **Where this applies** The New project source picker, not the project
> creation receipt or placement errors.
>
> **Why** A source is a local draft choice, not an allocated workspace or
> confirmation that work has started. Duplicate notices obscure that
> distinction and can leave irrelevant entries in Issues when clipped.
>
> **How to check it** With a nonempty draft, choose a source, cancel a change,
> then clear it. The field confirms each result while the prompt stays put.
> A rejected source leaves the draft intact and says what needs correcting.

> **Prefer** making targeted Resume the way out of interrupted sessions.
> Recover a verified reboot directly; when only the owner can establish
> that the previous session is closed, offer that decision in place.
>
> **Where this applies** An explicit owner Resume after a crash, not
> startup, batch recovery, an agent request or an active writer.
>
> **Why** A person who just rebooted the machine usually knows what
> happened. They shouldn't need to edit evidence files. A CLI caller
> needs an explicit opt-in before taking responsibility for that decision.
>
> **How to check it** Resume the director from General. A verified reboot
> needs no second step. For an unverified previous boot, check the target,
> risk and way back, cancel, then confirm separately. Plain CLI Resume
> should explain how to make the same decision for that one agent.

> **Prefer** the same fuzzy search for files and folders regardless of how
> the path starts. Let the owner finish a folder reference or continue inside it.
>
> **Where this applies** Demi’s `@` popup in chat and New project. The
> Repository field chooses a folder locally; it isn't a prompt.
>
> **Why** An explicit prefix says where to look. It shouldn't make a nested
> file disappear, or force the owner to select a child to mention a repo.
>
> **How to check it** In a workspace-free chat, finish `@~/code/repo/` with
> Enter, then try Tab and type a nested filename. Check the exact reference
> and caret, including a path with spaces. Neither completion sends.

> **Prefer** treating a confirmed message or steer to a project lead as
> catching up on that project’s earlier reports.
>
> **Where this applies** The lead’s chat, not General, worker chats or Inbox.
> Browsing or drafting alone should leave Updates untouched.
>
> **Why** Updates help the owner catch up. Once they’re steering that project,
> manually clearing old reports is extra work. General has many threads;
> sending there says nothing about which projects the owner has read.
>
> **How to check it** With two reports pending, steer one lead. Check that
> the other project and any report arriving during the send remain in Updates,
> and the owner stays in the chat they chose.

> **Prefer** keeping codemode’s tool calls individually readable, with a
> quiet connector back to the script that started them. No group fold.
>
> **Where this applies** Visible tool rows in the transcript. Preserve event
> order and keep the row flat if its parent is missing or the path is broken.
>
> **Why** A separate tool row can look like a new action by the model.
>
> **How to check it** Expand a multiline result, copy across child rows,
> then switch between Quiet and All. Neither the connector nor a hidden
> tool should become new transcript text.

### For agents maintaining this guide

Leave unanswered prompts blank. Keep the owner's wording intact in the form.
Use explicit feedback to add or refine decisions above. Merge duplicates,
revise superseded guidance and flag ambiguous tradeoffs for discussion.
A request to shorten one label alone says nothing about labels everywhere.
Keep private feedback, temporary review URLs and chronological logs out of
this file.
