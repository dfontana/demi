# S5 spike: Codex render stack in Rust for `demi-render`

**Verdict: hybrid.** Vendor Codex's markdown, wrapping, highlighting and diff modules close to
verbatim. They compiled after about 15 minutes of mechanical work, with 38 changed upstream lines
and 157 lines of stubs. Do **not** vendor Codex's streaming controller: it is built around
terminal scrollback. Own a thin layer (216 LOC) for items, tool cards, stream-tail freezing and
Mermaid routing. Render Mermaid with `merman`, plugged into Codex's existing Mermaid seam. The
fallback rule "own markdown on pulldown-cmark" does not trigger.

## Setup
- Toolchain: stable `rustc 1.99.0 (b940084d7 2026-09-28)`, edition 2024, on a 4-core machine.
- Upstream: `openai/codex` at tag `rust-v0.164.0`, commit `6aaac694803004a63c6f393d153c96d22521a6b9`,
  cloned to `/tmp/demi-spikes/s5/codex`.
- Layout: one crate. The vendored files keep Codex's paths under `src/`, so `crate::…` resolves
  unchanged. Demi's glue is in `src/demi/`, the stubs in `src/shims.rs`, the demo in
  `src/bin/demo.rs`. `NOTICE` and `LICENSE-CODEX` cover Apache-2.0; upstream files have no
  per-file license headers.
- Run: `cargo run --bin demo` (vendored `codex-mermaid`) or `… --release --features merman`.

## Extraction numbers
| item | value |
|---|---|
| effort | about 15 min of agent wall time to a clean `cargo check`, about 30 min with the demo. A human would need roughly half a day. Nothing stalled; the budget was never close. |
| vendored | 49 files, 21,466 LOC including inline tests, **12,882 non-test LOC** (`codex_mermaid/`: 1,502) |
| pulled in beyond the requested list | `markdown_render/*` submodules (math, directives, local/web links, tables, task lists, list spacing, preferences, stream metadata, mermaid), `markdown_copy` (871, woven through the Writer), `assistant_directives`/`git_action_directives` (523), `terminal_hyperlinks` (1.6k), `table_detect`, `terminal_palette`, `style`, `render/renderable`, `line_truncation`, `color`, `width` |
| upstream edits | 38 changed lines in 11 files: import rewrites to `crate::shims::…`, color level hard-coded to truecolor, the crossterm `SetCursorStyle` replaced |
| stubs (`shims.rs`) | 157 LOC: terminal detection/probe, `TuiRendering` config, POSIX-only `PathUri`, hash-location suffix, git root (always `None`), clipboard `CopyFormat`, inline-visualization passthrough, Mermaid routing |
| dead code | about 117 unused items: copy/selection helpers, theme listing, preview APIs |
| not vendored | `tui/src/streaming/` (about 4k LOC: controller, chunking, commit_tick, table_holdback), coupled to scrollback and animation ticks |
| glue written | `demi/mod.rs` 187 + `demi/mermaid.rs` 29 = **216 LOC** (budget 300), plus `lib.rs` 25 and the demo (139, not counted) |
| direct deps | ratatui 0.30.2 (`unstable-widget-ref`, `unstable-rendered-line-info`), pulldown-cmark 0.10, syntect 5 (`regex-onig`, builds a **C** library), two-face 0.5, diffy 0.4, textwrap, unicode-segmentation/width, itertools, regex-lite, url, urlencoding, pathdiff, serde, tracing. 142 crates in total. |
| clean release build | **56.8 s**. Incremental after a glue edit: 20 s release, 3 s debug. |
| demo binary (release, stripped) | **3.96 MB** (mostly two-face's syntax and theme dumps) |
| + merman (`ascii`, flowchart + sequence) | clean build **121 s (+64 s)**, binary **9.72 MB (+5.8 MB)**, +55 crates |
| speed (release) | 8 full transcript renders take 54 ms. The first highlighted block costs 6 ms (lazy syntax load), later ones 0.5 ms. Mermaid takes 4–10 ms. |

## What was rendered (`out/`)
`{pi,claude}-{collapsed,expanded}-w{100,40}`, `streaming-w{100,40}`,
`mermaid-{merman,codex-mermaid}-w{100,40}`. Every line fits its width once `Read` output is
wrapped. Codex leaves code blocks unwrapped on purpose, so Demi wraps tool output itself.
```
✓ edit src/range.ts → +1 -1                      (collapsed: diff always shown, ≤12 rows)
      3 -  for (let i = 0; i <= n; i++) {          (syntect colors on red/green row bg)
      3 +  for (let i = 0; i < n; i++) {
✓ $ npm test -- range → ℹ fail 0                 (expanded adds the dimmed terminal output)
linear.get_issue ✗ id=DEM-12 → MCP server 'linear' not connected   (unknown/MCP compact row)
 Check              Before    After
━━━━━━━━━━━━━━━━━  ━━━━━━━━  ━━━━━━━
 range(3).length    4         3
• src/grid.ts builds rows with                   (w40: list continuation indent kept)
  Array.from, which is long enough to
```
**Streaming.** `StreamingMarkdown` (30 LOC) re-renders only the source after Codex's
`last_top_level_block_start` and caches everything before it. With 47 deltas of 9 bytes, frozen
rows never changed and the final frame matched a one-shot render byte for byte at both widths.
**Bug fixed:** freezing at a pulldown block boundary split a table mid-stream (a trailing `|`
parsed as a paragraph); freezing only at `\n\n` fixed it (cf. Codex `table_holdback.rs`).

## Mermaid (merman 0.9.2, `default-features=false`, `ascii` + `diagram-flowchart` + `diagram-sequence`)
- **API.** About 15 lines: `Renderer::new().render(RenderRequest::ascii(src, OperationControl::new(),
  AsciiRequest{options: AsciiRenderOptions::unicode(), viewport: AsciiViewportPolicy::with_max_width(w)
  .overflow(OverflowPolicy::Error), ..}))`, then `RenderOutput::Ascii(Some(o))` and `o.as_text()`.
  It is verbose but explicit (budgets, cancellation, deadlines). Output is plain text with no
  ANSI. It routes through Codex's `markdown_render/mermaid.rs` seam, which already shows a notice
  plus the highlighted source on any error.
- **Results.** Flowchart TD at w100 rendered well (diamond, edge labels, 73 columns). At w40 it
  was TooWide, so the source was shown. The sequence diagram fits at both widths.
- **Trap.** `OverflowPolicy::Fallback` (the upstream example's choice) emitted a ~200-line
  `model.nodes[0].id: "A"` key/value dump at w40. Use `Error`.
- **Bad input.** `Diagram parse error (flowchart-v2): Unexpected character at 24`. A family that
  is not compiled in reports `Unsupported diagram type: pie; enable the diagram-pie … feature`.
  There were no panics.
- **ASCII families** (with `all-diagrams`). Diagrammatic, partial: flowchart, sequence, state,
  class, er, swimlane, xychart. Text summary: gantt, gitgraph, journey, kanban, mindmap, packet,
  timeline, treeView. Unsupported: pie, c4, block, architecture, sankey, zenuml, …
- **Charset through zmx 0.8.1.** `zmx run … cat` followed by `zmx history` returned all 63 lines
  byte-exact, including `╱ ╲ ◄ ┈ ▼`. A visual kitty reattach was not checked.
- **Alternative already in the tree.** Codex's own `codex-mermaid` (1.5k LOC, unicode-width only;
  flowchart, sequence, state, class, er) adds about 0 MB. Its TD flowchart becomes a stacked column
  with side lanes, and both diagrams were TooWide at w40. merman's quality is better, at +5.8 MB
  and +64 s of build time.

## Own renderer on pulldown-cmark (estimate)
Codex's Writer is 3.3k LOC, about half of it copy tracking, math, directives and link policy. A
Demi-only renderer needs a Writer for blocks, inline, lists and quotes (≈700), width-fitted
tables (≈350), span-aware wrapping (≈250), syntect highlighting (≈120), a diff gutter (≈250), a
streaming freeze (≈60) and tool cards (≈200). That is **≈1.9k LOC plus tests, about 1–2 weeks** to match Codex's handling of CJK/emoji widths,
URL wrapping, list spacing and table fitting. Vendoring is 13k LOC that we don't write but do
re-sync.

## Risks
1. **Churn.** These are `pub(crate)` TUI internals, not an API. Pin a tag and script the resync
   (copy files, apply the import `sed`, build). Prune the ~117 dead items only after tests land.
2. **C dependency.** syntect `regex-onig` builds Oniguruma from C. `regex-fancy` is pure Rust, but
   two-face warns that some syntaxes need onig.
3. **Globals and host policy.** Theme, preferences and palette are process-global; set them once
   at startup. OSC 8 is stubbed as "kitty, no multiplexer", color as truecolor, `PathUri` POSIX-only.
4. **Tests.** The inline `#[cfg(test)] #[path]` test files were not copied, so `cargo test` won't
   compile until they are vendored (insta snapshots) or the declarations are removed.
5. **Size over speed.** First paint <50 ms looks fine (6 ms first highlight); binary is 4–10 MB.

## Recommended `demi-render` shape
```
crates/demi-render/        # no tokio/crossterm; ratatui core types only
  src/vendor/codex/…       # verbatim + scripted import rewrites; NOTICE, LICENSE-CODEX
  src/vendor/shims.rs      # host-policy stubs (terminal caps, config, links)
  src/lib.rs               # API below; vendored items stay pub(crate)
  features: merman (default) | codex-mermaid (zero-dep fallback)
```
```rust
pub fn init(theme: ThemeSpec, prefs: Rendering /*mermaid, math, tables, lists*/, caps: TermCaps);
pub struct RenderCtx<'a> { pub width: u16, pub cwd: &'a Path }
pub fn markdown(src: &str, ctx: &RenderCtx) -> Vec<Line<'static>>;
pub struct StreamingMarkdown; // new(ctx) · push(delta) -> frame · finish(); freezes at \n\n blocks
pub fn item(item: &TranscriptItem, ctx: &RenderCtx, view: ItemView /*expanded, thinking*/) -> Vec<Line<'static>>;
pub fn tool_card(tool: &ToolItem, ctx: &RenderCtx, view: ItemView) -> Vec<Line<'static>>; // per ToolKind; "harness:tool" overrides
pub fn diff(path: &Path, old: Option<&str>, new: &str, ctx: &RenderCtx) -> Vec<Line<'static>>;
pub fn code(src: &str, lang: &str, ctx: &RenderCtx) -> Vec<Line<'static>>; // highlighted + wrapped
```
The TUI caches each item's lines by (item revision, width, view); only the focused transcript renders.
