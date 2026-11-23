Ideas:
- Make the agent tree view collapsable into a sidebar, so it's easier to hide/show?
- Get the codex subscription %-left (5h, weekly) into the footer of demi?
- Make it easy to spawn new directors from within the TUI? I don't see a way right now at all
- "Threads" -- is there a way to organize discussion between the director<>owner so when managing multiple projects the context on
  each one doesn't overlap / make it hard to follow in chat? That honestly might just be the "new directors" use case
- Better workspace management -- it seems like dispatcher is relying on telling subagents to work in a workspace rather than providing them one. We should verify how that functionality works and interacts with it, since we know workspaces get created.
- Are agents actually using boards? I've yet to see one getting leveraged.
- We need to verify the review integration actually does anything useful. At the moment `space v` renders very weird on desktop (corrupt looking overlay) AND it doesn't ever have any diffs to register. I'd like this to be more like we can click on a subagent -> `space v` -> hunk gets opened against the assigned workspace's net diff for me to comment (or really if I can get a command to run and the harness loops on comments I leave then perhaps that avoids needless window management?). If work spans multiple workspaces then we can ask it to linearize across the subagents in the tree before reviewing?
