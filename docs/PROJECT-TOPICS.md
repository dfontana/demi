# Project discussions and update cutoffs

## Start a discussion on a regular project

- For an existing regular project, use `Space p n` in its Overview or exact project chat. This opens a separate project-origin discussion with the director; it is not a new project or an implementation-worker request.
- A lightweight project is different: its owner-held lead chat is already the project discussion. It does not offer or admit a second director-topic composer/send. Use the lead chat for that project; use `New project` in General or at the top of the Desk to start another lightweight project.
- Opening an empty regular-project discussion does not save a topic or send anything. Its local draft stays bound to that project's exact director and lead. The first accepted message creates the discussion and supplies its display title from the first nonblank line (up to 48 terminal columns and 160 UTF-8 bytes); the owner text itself remains verbatim.
- To change a regular project discussion's display title, select its row and press `r`. A changed title does not change the discussion identity or its original evidence. `Space c s` stashes/restores text only in the current exact conversation.

To rename a regular project's existing discussion, select its row in Overview and choose **Rename discussion** (`Space p r`). Renaming changes the display title, not the discussion identity or history.

## Existing director-origin discussions

Director-origin discussions created by earlier versions remain available through their existing Desk rows and saved links, including their original history and any prior project-link display. They are explicitly **Read only**: current Demi does not create, send to, rename or link these records. The old create/link controls are not a current workflow. Use **New project** (`Space n` in General or `n` at the top of the Desk) to start an independent owner-led project; use a project's Overview for a project-origin discussion.

A historical link is display metadata only and does not change the original director/topic identity, turn the record into a project-origin discussion, or grant authority. For diagnosis, the owner history API can inspect retained director-origin evidence using the original director and topic IDs. Recreating a director does not transfer its old history to the replacement. Keep old operation IDs and inspect history after an uncertain legacy send; never retry the write because a lookup or response was lost.

## Address, send evidence and history

A project-origin discussion uses an exact director/topic address and retains its verified project lead. Its sends go to the same director session as General, not to a new Pi session, and do not inject earlier topic text. The title is a display label, not a route or authority grant. A project-origin address stays with the project where it began; project replacement or removal does not retarget its history.

The daemon records the exact topic and operation before writing to Pi. An existing operation ID is never sent again. A refused send keeps the draft; after an uncertain outcome, inspect the exact topic history rather than retrying blindly. If the first send is unconfirmed without a saved row, use the local **Unconfirmed discussion** check. Starting another project discussion creates a separate draft; it does not resend or re-arm the unresolved one. These checks are local to the current TUI, so after reopening inspect durable history before deciding what to do. Project discussion sends require a running, idle director and do not queue, wake or resume it. With an older daemon that lacks the current discussion operations, only its existing project-topic behavior is available.

The Pi adapter verifies the opening and final reply of an isolated run. The daemon checks the frozen address and exact text, same session and launch, and live project origin. In Quiet, verified transcript entries can fold into a link; All keeps the originals. Mixed input, queuing, failures or missing evidence leave the transcript visible without a verified link. The owner-only `chat.stateV2` exposes both origins for exact requested keys; `chat.state` remains project-only for older clients. Replacing or removing a project does not retarget a topic or proof. The old director-origin history remains a read-only diagnostic record; the current Desk does not provide director-origin creation or mutation controls.

General `/new` changes the director's Pi session, not its identity. Regular
project discussions and their exact histories remain in place, but the next
message starts from the director's **new** context. It does not replay the
discussion. An older submission or reply retains its original session proof;
it cannot turn into a link on a new General transcript. This differs from
replacing the director, which does not transfer those conversations.

## Updates

Updates shows the latest qualified lead settlement per project newer than its stored cutoff. Acknowledge only the exact visible settlement IDs: the daemon verifies their frozen source lane, checks they still belong to the current director and lead, and moves each cutoff forward without skipping newer arrivals. The header count and the Desk's **Update** label use those same checkpoints. Acknowledging progress never changes transcript folds, answers a request, claims a delivery, or writes to a harness. Browsing or folding replies doesn't change a checkpoint.
