# Project Desk design reference

An offline, interactive reference for Demi v0.1.8. **v0.1.8 illustration**
means a source-backed workflow with hand-edited terminal cells, sample data
and abbreviated chrome, not a release capture or a promise about every layout.
**Current working-tree illustration** identifies hand-edited examples of
approved but unreleased behavior from this checkout; it is not a release
capture or a claim about the shipped UI. **Historical** identifies preserved
PTY comparisons and v0.1.1 controls that are no longer current, including Set
aside and Set aside list; these records are read-only and never navigation or
instructions for the current UI. **Design only** identifies proposals; their
links compare ideas, not working keys. Use the [owner guide](../guide.md)
for the installed app.

## View it locally

From the repository root, with Python 3.9+ (standard library only):

```sh
python3 docs/project-desk/build.py --check
preview=$(mktemp -d)
python3 docs/project-desk/build.py --out "$preview"
```

Open the printed `index.html` in a browser. No daemon, server, provider, external font download or JavaScript is needed. Click links to step through examples; the browser does not bind the terminal keys. Change grid size without changing scenes. The 54×28 phone example represents a keyboard-open terminal; 40×22 is the tight stress case, not a breakpoint in Demi.

- **Map → Daily use:** Open an empty New project draft, set an optional repository source, and submit only once. The status-only example checks one opaque operation in the originating TUI; creation is not evidence of prompt delivery. A New project lead is an ordinary project worker with a private cwd and no JJ workspace. For isolated work it uses ordinary `dispatch` with the exact source and scoped brief; `request_workspace` is only a legacy tool for already-running bridges. The bound `/work/atlas` source is not the lead's cwd or a workspace. `Space p w` from the lead reads its own cwd. In this example, Mira is an eligible direct isolated creator, so her exact chat targets her for Workspace and External review. A nested or shared worker may leave Workspace targeted at the project lead; review remains gated by the exact original creator and its own managed workspace. See [owner-led projects](../guide.md#owner-led-projects) and [check before retrying](../guide.md#check-before-retrying).
- **General → Fresh conversation:** Review `/new` before replacing only the addressed director's conversation. It is neither New project nor Pi's native `/new`. See [starting fresh in General](../guide.md#starting-fresh-in-general).
- **Desk → Project Overview:** Enter opens a row; Space exposes scoped commands. The shared Overview presents the lead chat and its direct workers with actual status and available context; selection opens the exact worker, while deeper nesting remains in the Desk tree. Existing discussion rows, Inbox decisions, handler state and a real originating-TUI First prompt receipt remain separate. No inferred “Implementer” row or empty-topic filler is added. The Project menu is shared across project contexts: `n` opens a project-origin discussion regardless of workspace placement, and `r` renames the selected writable discussion or (when eligible) the owner-led project. `w` reads the exact lead's cwd from the lead/Overview, or the exact worker's workspace from that worker chat. A highlighted worker row does not retarget these commands. Old director-origin discussions are still browsable history, not a second active conversation. See [project discussions](../guide.md#project-discussions) and [discussion identity and cutoffs](../architecture.md#project-discussions-and-cutoffs).
- **Project handling:** `Space p h` changes who handles the exact branch. Hand back lets admitted work finish, leaves private decisions with you in Inbox and keeps your draft. Later shared work reuses the same conversation. See [Upgrade and rollback](../guide.md#upgrade-and-rollback) before switching.
- **Review → Artifacts:** From General, choose General in the Project target chooser, press Enter to open **Space p · General** (only `a Artifacts`), then list only that director's publications across `/new`. From a project chat, topic or Overview, `Space p a` lists the selected project; from the exact worker chat it lists that worker's subtree. In the working tree, Enter asks the TUI host to open the selected link (the remote host over SSH); `y` copies it. Republishing the same key reuses the link and the viewer opens the latest edition. `Ctrl+r` refreshes only that scope, and `u` opens an edition-pinned Unpublish review. See [review artifacts](../guide.md#review-artifacts).
- **Keys, Issues and Updates:** Compare local help with the Space leader, read a notice without treating it as a receipt, and acknowledge only an exact visible report detail. From the list, `Space p l` opens the selected lead without acknowledging. In chat, `Space v` switches between Quiet and All; `Space u` opens Updates again. In report detail, `l Lead & ack` acknowledges only after exact navigation succeeds; loading, unavailable or already-covered details offer `l Lead` without acknowledgment. Updates contains no bulk acknowledgment or Inbox section. The lead’s Quiet chat and report excerpts hide the verified outcome line; All/raw retains it. See [find an action](../guide.md#find-an-action), [project reports](../guide.md#project-reports) and [diagnose infrastructure](../guide.md#diagnose-infrastructure).

If sharing a revision, rebuild into a new empty directory outside the checkout. Publish only the generated bundle with entry `index.html`, using the [artifact workflow](../guide.md#review-artifacts). Never publish the checkout or scratch directory.

## Maintain the reference

- `scenes/<area>/<id>.json` contains one scenario: title, caption, note, optional comparison (`pair`), actions and five grids. Keep IDs stable and register new scenes in `gallery.json`. Each action is `[key hint, label, destination ID]`; use `Example` for a transition that is not a key in that view. Match active controls, labels, target and effect. An illustration may abbreviate chrome but must not imply a retired or nonexistent action works. Mark approved but unreleased current-checkout scenes with `working_tree: true`; the renderer labels them separately from shipped and historical examples. Remove the flag as part of the release that ships the workflow.
- Preserve `scenes/today` PTY cells and `scenes/topics` legacy cells. Historical controls are not clickable. The six files for retired synthetic return-note and handback-blocker scenes are archival source, excluded from `gallery.json`; the v0.1.1 Set aside and Set aside list scenes remain explicitly labeled in a separate read-only history group, never in current navigation or menu references. Mark other unshipped interaction scenes with `design_only`; the static renderer omits their simulated keys and inline grid links.
- Each grid row is a string. `{style}` changes style, `{style:destination}` adds a local link, `{:destination}` uses default ink, and `{}` resets both. Use single-cell characters. The right edge is padded automatically. `moving` marks spare thin-rule cells for Echo; the renderer crops the animated PNG and restores the thin rule under reduced motion. Today captures stay static.
- `leader.json` gives the menu vocabulary; corresponding scene actions give destinations. The generated key reference includes context-specific examples, not a list of keys available in every view. Update terminal hints, actions, menu entries and guide together. Keep archived proposals and live keys separate.
- `build.py` defines shared navigation, design notes and the renderer; `desk.css`, `layout.css` and `system.css` define the presentation. Offline Issues derive from source grids. Only an exact visible report detail can be acknowledged; loading, empty, unavailable, stale or already-covered detail cannot. `l Lead & ack` acknowledges after exact navigation succeeds; `l Lead` navigates without acknowledgment when the detail is not eligible.
- Run `--check` after edits: it checks dimensions, styles, bundle limits, action destinations and rendered local links without writing files. The generated gallery is capped at 128 files and 16 MiB total; each asset must be smaller than 256 KiB. If rendering with `--out`, use a new or empty directory outside the checkout. Follow affected reader journeys at phone, tight and desktop sizes. Static checks are not runtime, provider or interactive device evidence.
