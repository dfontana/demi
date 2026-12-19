# Project Desk design reference

An offline, interactive reference for Demi v0.1.1. **v0.1.1 illustration** means a source-backed workflow with hand-edited terminal cells, sample data and abbreviated chrome, not a release capture or a promise about every layout. **Historical** identifies preserved PTY comparisons and retired director-discussion controls. **Design only** identifies proposals; their links compare ideas, not working keys. Use the [owner guide](../guide.md) for the installed app.

## View it locally

From the repository root, with Python 3.9+ (standard library only):

```sh
python3 docs/project-desk/build.py --check
preview=$(mktemp -d)
python3 docs/project-desk/build.py --out "$preview"
```

Open the printed `index.html` in a browser. No daemon, server, provider, external font download or JavaScript is needed. Click links to step through examples; the browser does not bind the terminal keys. Change grid size without changing scenes. The 54×28 phone example represents a keyboard-open terminal; 40×22 is the tight stress case, not a breakpoint in Demi.

- **Map → Daily use:** Open an empty New project draft, set an optional repository source, and submit only once. The status-only example checks one opaque operation in the originating TUI; creation is not evidence of prompt delivery. From the Overview, open the exact implementation worker's chat before choosing Workspace or External review. See [owner-led projects](../guide.md#owner-led-projects) and [check before retrying](../guide.md#check-before-retrying).
- **General → Fresh conversation:** Review `/new` before replacing only the addressed director's conversation. It is neither New project nor Pi's native `/new`. See [starting fresh in General](../guide.md#starting-fresh-in-general).
- **Desk → Project Overview:** Enter opens a row; Space exposes scoped commands. On a regular project, New discussion and Rename discussion are Project commands. The lightweight lead chat is already its own discussion. Old director discussions are browsable history, not a second active conversation. See [project discussions](../guide.md#project-discussions) and [discussion identity and cutoffs](../architecture.md#project-discussions-and-cutoffs).
- **Keys, Issues and Updates:** Compare local help with the Space leader, read a notice without treating it as a receipt, and acknowledge progress without answering requests. See [find an action](../guide.md#find-an-action) and [diagnose infrastructure](../guide.md#diagnose-infrastructure).

If sharing a revision, rebuild into a new empty directory outside the checkout. Publish only the generated bundle with entry `index.html`, using the [artifact workflow](../guide.md#review-artifacts). Never publish the checkout or scratch directory.

## Maintain the reference

- `scenes/<area>/<id>.json` contains one scenario: title, caption, note, optional comparison (`pair`), actions and five grids. Keep IDs stable and register new scenes in `gallery.json`. Each action is `[key hint, label, destination ID]`; use `Example` for a transition that is not a key in that view. Match active controls, labels, target and effect. An illustration may abbreviate chrome but must not imply a retired or nonexistent action works.
- Preserve `scenes/today` PTY cells and `scenes/topics` legacy cells. Historical controls are not clickable. The six files for retired synthetic return-note and handback-blocker scenes are archival source, excluded from `gallery.json`. Mark other unshipped interaction scenes with `design_only`; the static renderer omits their simulated keys and inline grid links.
- Each grid row is a string. `{style}` changes style, `{style:destination}` adds a local link, `{:destination}` uses default ink, and `{}` resets both. Use single-cell characters. The right edge is padded automatically. `moving` marks spare thin-rule cells for Echo; the renderer crops the animated PNG and restores the thin rule under reduced motion. Today captures stay static.
- `leader.json` gives the menu vocabulary; corresponding scene actions give destinations. The generated key reference includes context-specific examples, not a list of keys available in every view. Update terminal hints, actions, menu entries and guide together. Keep archived proposals and live keys separate.
- `build.py` defines shared navigation, design notes and the renderer; `desk.css`, `layout.css` and `system.css` define the presentation. Offline Issues derive from source grids. Update detail illustrates sanitized Markdown, width-aware wrapping and full-detail scrolling; do not offer acknowledgment for a missing or empty excerpt.
- Run `--check` after edits: it checks dimensions, styles, bundle limits, action destinations and rendered local links. Follow affected reader journeys at phone, tight and desktop sizes. Static checks are not runtime, provider or interactive device evidence.
