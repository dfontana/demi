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
and **Design** are good starting points. In **Map → Daily use**, try **Director
topic → rename → link a project** to start with no projects and follow the same
discussion into a project overview. Switch widths without leaving the example.
The phone reference is 54 columns by 28 rows with a keyboard open.

The local build also produces the complete static review bundle. Rebuild into a
new empty directory when sharing a revision. Publish only the resulting files
with entry `index.html` using the [artifact workflow](../OPERATIONS.md#review-artifacts).
Do not publish a checkout or scratch directory. The reference does not depend
on the lifetime of any hosted link.

## Update a discussion

* `scenes/<area>/<id>.json` is one interactive state. Edit its title, caption,
  behavior note, optional comparison (`pair`), actions, and terminal rows. Each
  action is `[key hint, label, destination ID]`. Keep IDs stable. For a new
  scene, add its path in `gallery.json` in the desired reading order.
* Each screen is an array of rows, one string per terminal line. `{style}`
  changes style, `{style:destination}` adds a local link, `{:destination}`
  uses default ink, and `{}` resets both. For example,
  `{pine-bold:issues}Issues{}  3 open`. The right edge is padded automatically.
  `moving` is reserved for an animated run of horizontal rule cells.
  Use single-cell characters, not literal braces or terminal escapes. The
  grids are design fixtures in terminal cells, not a second implementation of
  the app or a terminal emulator.
* `gallery.json` defines the five viewport keys, style triples and chapter
  membership. `leader.json` gives the visible menu vocabulary; destinations
  come from the corresponding menu scene actions. When changing a chord,
  update the terminal hints, actions, menu rows and key guide together.
* `build.py` contains the shared navigation, design and behavior guides,
  interaction templates and static renderer. Offline issue scenes are derived
  at build time from their editable source grids, so local triage transitions
  retain truthful connection status without duplicate scene JSON. `desk.css`,
  `layout.css` and `system.css` layer the terminal theme, responsive grid, and
  site chrome. `build.py` generates one small `motion-<cells>.png` (APNG) for
  each distinct `moving` rule length. The three-cell comet moves right by one
  terminal cell every 90 ms and wraps. Reduced motion hides the image and shows
  the original thin rule. Today captures stay static.
* Run `--check` after edits. It checks dimensions, style tokens, bundle limits,
  every declared action destination (including actions not displayed by a
  specialized renderer), and local link targets. Review the affected path on
  phone and desktop too, including the tight 40×22 view. Keep rendered bundles
  outside the repo. Preserve baseline PTY references under `scenes/today`
  unless intentionally recording a new comparison with an offline fixture;
  normalize temporary sample paths so captures remain stable.
