# Project Desk design reference

The editable source of the unified interactive Project Desk review, including the
current-at-design-time TUI captures, proposed layouts, controls, and build plan.
These are discussion fixtures, **not** a report of which behaviors have shipped.
For operation of the installed app, use the [owner guide](../../README.md).

## View it locally

From the repository root, with Python 3.9+ (standard library only):

```sh
python3 docs/project-desk/build.py --check
preview=$(mktemp -d)
python3 docs/project-desk/build.py --out "$preview"
```

Open the printed `index.html` path directly in a browser. No daemon, server, live
provider, external font download, or JavaScript is needed. Tap the action links
to simulate keys. **Map** indexes the flows; **Space**, **Issues**, **Keys**,
and **Design** are good starting points. In **Map → Daily use**, try **New
project → owner-held discussion → implementation worker chat**. The opening
screen is a local unsent draft; subsequent fixtures distinguish the exact
creation-status check and receipt from prompt delivery, then open the actual
implementation worker chat before using its workspace/review commands. The
**Historical director discussions** area preserves old create/link screens as
dated read-only reference, not as current controls. Switch widths without
leaving the example.

**Scope:** this reference follows the verified runtime/TUI behavior for
project creation, status-only checks, regular-project discussions, handback
previews and isolated implementation placement. The exact start Operation ID
is opaque and can be checked only by the originating TUI while it holds the
attempt; a status read never resubmits. A creation receipt proves project
creation, not delivery of the original prompt. For held-input recovery and its
read-back, follow the [operator instructions](../OPERATIONS.md#check-before-retrying).
The phone reference is 54 columns by 28 rows with a keyboard open. Start at
**Keys** for same-key reviews (`Space q q`, Project Set aside, Agent and Tree);
open **Updates → Cedar → Update detail** to see Markdown styling on phone and
desktop.

The local build also produces the complete static review bundle. Rebuild into a
new empty directory when sharing a revision. Publish only the resulting files
with entry `index.html` using the [artifact workflow](../OPERATIONS.md#review-artifacts).
Do not publish a checkout or scratch directory. The reference does not depend
on the lifetime of any hosted link.

## Update a discussion

* `scenes/<area>/<id>.json` is one reference state. Edit its title, caption,
  behavior note, optional comparison (`pair`), actions, and terminal rows. Keep
  historical `scenes/today` captures and legacy director-topic screens intact;
  label obsolete interactions as historical/read-only rather than current
  commands, and never make retired controls clickable in the generated guide.
  Each action is `[key hint, label, destination ID]`. Keep IDs stable. For a new
  scene, add its path in `gallery.json` in the desired reading order. A
  two-step action opens a review first and confirms on a fresh press of the
  same key (for example, `Space q` then `q`, or `Space a p p` for Park). Keep
  the displayed key, scene action and destination in sync; don't imply Enter
  is the confirmation unless that interaction explicitly uses Enter.
* Each screen is an array of rows, one string per terminal line. `{style}`
  changes style, `{style:destination}` adds a local link, `{:destination}`
  uses default ink, and `{}` resets both. For example,
  `{pine-bold:issues}Issues{}  3 open`. The right edge is padded automatically.
  `moving` marks the spare horizontal rule cells starting beside the activity label.
  Use single-cell characters, not literal braces or terminal escapes. The
  grids are design fixtures in terminal cells, not a second implementation of
  the app or a terminal emulator.
* `gallery.json` defines the five viewport keys, style triples and chapter
  membership. `leader.json` gives the visible menu vocabulary; destinations
  come from the corresponding menu scene actions. When changing a chord,
  update the terminal hints, actions, menu rows and key guide together.
* `build.py` contains the shared navigation, design and behavior guides,
  interaction templates and static renderer. The Update detail fixture
  (`scenes/desk/source.json`) demonstrates Markdown hierarchy, emphasis, lists
  and inline code in terminal-cell styles; document width-aware wrapping,
  sanitized text, full-detail scrolling and resize behavior. Never offer
  acknowledgment for a missing or empty excerpt. Offline issue scenes are derived
  at build time from their editable source grids, so local triage transitions
  retain truthful connection status without duplicate scene JSON. `desk.css`,
  `layout.css` and `system.css` layer the terminal theme, responsive grid, and
  site chrome. `build.py` generates small `motion-<cells>.png` (APNG) assets
  for Echo’s three-, five-, and seven-cell windows. Sixteen 50 ms frames loop
  in place, including intentional repeats. Four spare cells show the center
  three, five or six show the center five, and fewer than four show no dots.
  The rest of the rule stays static. Reduced motion restores the thin rule
  across the entire line. Today captures stay static.
* Run `--check` after edits. It checks dimensions, style tokens, bundle limits,
  every declared action destination (including actions not displayed by a
  specialized renderer), and local link targets. Review the affected path on
  phone and desktop too, including the tight 40×22 view. Verify each
  confirmation's painted target, same-key route and repeat/release behavior,
  while preserving Enter for navigation and forms that advertise it. Keep
  rendered bundles outside the repo. Preserve baseline PTY references under `scenes/today`
  unless intentionally recording a new comparison with an offline fixture;
  normalize temporary sample paths so captures remain stable.
