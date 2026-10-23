# S5b: pinned render crates, not product implementation

**Recommendation:** no vendoring; use the pinned stack below and own the small presentation layer.
Owner-approved: pinned dependencies, merman, dense tools, click/Enter expansion. **Not approved:**
Oniguruma as the default. The spike selects it for measured latency; it adds a **C compiler/build**.
The pure-Rust alternative works. `SURVEY.md` + `evidence/crates-survey.json` record fresh registry
versions/downloads/releases/licenses/compatibility (2026-10-24 UTC); alternatives were not benchmarked.

## Exact choices
- `tui-markdown =0.3.12`, **default-features=false**; ratatui Text, inline/list/table rendering.
  Its core ^0.1 resolves to 0.1.2, shared with `ratatui =0.30.2`; no type conversion.
- `pulldown-cmark =0.13.5`, defaults off; offsets for top-level fences and blank-line holdback.
- `syntect =5.3.0`, defaults off, `parsing`; `two-face =0.5.2` (lock: `0.5.2+bat-0.26.1`).
  Select **one**: `onig` = regex-onig + syntect-onig; `fancy` = regex-fancy + syntect-fancy.
- `similar =3.2.0`, defaults off, `std,text`; line changes/indices; own unified-style gutter.
- `merman =0.9.2`, defaults off, `ascii,diagram-flowchart,diagram-sequence` only.
  `OverflowPolicy::Error`; parse/unsupported/overflow errors show a notice plus source.
- `unicode-width =0.2.2`, `unicode-segmentation =1.13.3`; styled grapheme-aware wrapping/truncation.
- Demo only: `crossterm =0.29.0`, ratatui's crossterm backend. Library proposal has neither
  crossterm nor tokio. All direct dependencies are exact-pinned; `Cargo.lock` is included.
- No published OpenAI TUI/markdown/Mermaid/diff crate found under the surveyed Codex names.
  `codex-protocol` exists but is a third-party fork and not rendering. No git/vendored fallback.
  Other options: compatible but tiny markdown-ratatui/codewandler/hjkl ecosystems; ^0.29 renderers
  need conversion; mdstream has no Text renderer; clankerdiff needs Rust 1.98; ratatui-diff is reserved.

## Quality versus S5 / S1
Fresh `out/`: Pi/Claude + dense tool fixtures, collapsed/expanded at 100/40; plain + ANSI snapshots.
All collapsed tools are **one physical row**, including edits (S5 always showed the diff).
Read/search/execute/edit/fetch/MCP/delegate are covered. Click any tool-body/header row to toggle;
Enter toggles focus, `,`/`.` navigate; reflow/scroll hit maps agree with ratatui's actual buffer.
Expanded diffs have syntax foregrounds, +/- numbers, red/green tints, 3-line context and omitted
hunk separators; missing-final-newline changes are marked. No intraline or side-by-side diff.
Tables are boxed like S1, not S5's lighter rules; narrow cells can become very tall. Code wraps,
links display their URL rather than OSC 8. Lists retain hanging indentation; a quote's continuation
is indented but doesn't repeat `>`; nested fences retain literal fences and lack our highlighting.
Merman matches S5: flowchart works at 100, source fallback at 40; sequence fits both; bad input falls back.
`out/edge-cases.txt` exposes task lists, CJK/emoji, narrow tables, quotes and nested code honestly.

## Streaming / substantive fixes
52 nine-byte frames at each width: **zero changed frozen rows**, final text/styles equal one-shot,
on both backends. Automated tests also use one-byte chunks, table prefixes, blank lines inside fences,
loose lists, setext headings, references/footnotes and Unicode. Full-document reference definitions
are serialized container-free from parser-resolved labels/URLs/titles and prepended, preserving
first-definition precedence across fences without phantom quote/list content (round-2 R1).
**Correction to recovered implementation:** blank lines alone do not make caching safe for forward
references. This spike re-renders the full document and advertises only a conservative stable prefix
before a top-level blank-line boundary; candidates containing `[` are held back. Tail-only caching is
**not implemented** now. Cross-fence footnote numbering remains a limitation, not a correctness claim.
Round-2 R2 shrinks continuation indent for wide Indic graphemes; oversized ones still become `�`.
Other fixes: tiny/zero widths, long body notices and diff separators; whole graphemes across styles;
explicit newlines/tabs/controls; overflow-safe scrolling and cache removal. These have regression tests.

## Measurements (fresh unless labeled recovered)
Linux x86_64, 4 logical CPUs, **rustc 1.96.1**, pinned locally. One empty-target release build per
backend; warm registry/toolchain cache, default parallelism, no sccache, strip=true; full demo binary.
Counts deduplicate host `cargo tree` packages, exclude root, include proc-macro paths; not lock entries
or tree output lines. Raw build/demo logs and machine-readable summaries are in `evidence/`.

| with merman | clean wall | stripped bytes | normal / normal+build deps | first TS highlight |
|---|---:|---:|---:|---:|
| onig (spike default) | 104.951 s | 10,015,136 | 163 / 171 | 23.49 ms |
| fancy (pure Rust) | 107.865 s | 11,471,168 | 166 / 170 | 286.81 ms |

Fresh first Rust: 7.70 vs 31.75 ms; Python: 4.31 vs 42.88 ms; shell: 3.11 vs 44.17 ms.
These are one process, one shared syntax-set load followed by first-use grammar compilation; not
independent cold-process samples or a first-paint guarantee. Repeated Rust: 0.134/0.255 ms.
Onig: 12 transcript renders incl. file writes 45.97 ms; 20 cold dense-expanded layouts 207.32 ms.
Recovered earlier S5b, **not rerun without merman**: onig 41.18 s / 3,742,728 B; fancy 45.29 s /
4,952,672 B. Earlier with-merman 92.52/96.56 s and 200/203 tree **lines** are not fresh dependency counts.
S5 reported 121 s / 9.72 MB with merman, 56.8 s / 3.96 MB without, plus 12,882 vendored non-test LOC;
different toolchain/method, not a controlled speed comparison. Removing vendoring is the main win.
Owned now: **949 nonblank/non-// library lines** (1,043 physical), 575 nonblank demo/fixture lines
(595 physical), 451 nonblank test LOC (484 physical); `scripts/loc.py` → `evidence/loc.json`.
Formatting differs from recovered 533 dense source lines. M1 estimate: **1.2–1.8k owned non-test lines
plus tests**, for robust wrap/context/cache/presentation policy.

## Proposed demi-render API (not implemented protocol integration)
```rust
Renderer::item(&demi_protocol::TranscriptItem, &RenderCtx, ItemView) -> RenderedItem;
Renderer::markdown(&str, &RenderCtx) -> Vec<Line<'static>>;
Renderer::diff(&Path, Option<&str>, &str, &RenderCtx) -> Vec<Line<'static>>;
TranscriptView::layout(&[TranscriptItem], &RenderCtx, &ViewState) -> Layout;
ViewState::toggle(ItemId); // expanded set, focus, thinking; cache key = id/revision/width/view/theme
Layout::hit(viewport: Rect, scroll: usize, column: u16, row: u16) -> Option<Hit>;
StreamingMarkdown::push(&str) -> StreamFrame; // rows + stable_rows; finish; recreate on resize
```
Input is normalized **protocol only**; local `model.rs` is a trimmed stand-in, not a harness schema.
One prewrapped Line = one screen row; no second ratatui wrapping. Host validates viewport x/y and
translates mouse events; hit ranges include expanded bodies, exclude separators. No provider/session IO.

## Reproduce / remaining risks
From this directory (cached crates/toolchain required):
```sh
bash scripts/validate.sh
bash scripts/isolated.sh python3 scripts/measure.py onig
bash scripts/isolated.sh python3 scripts/measure.py fancy
bash scripts/isolated.sh cargo run --locked --example edge > out/edge-cases.txt
bash scripts/isolated.sh python3 scripts/loc.py
```
Fresh round-2 post-fix: fmt, strict Clippy default + fancy/merman, **18/18 tests (17 integration + 1 unit)
in each of four configurations**; widths 0..100, 1/9-byte streams, styles and hit maps pass.
Both release PTY smokes + default snapshots exit=0; mouse/raw restored. Before-fix regressions exit=101
(`evidence/round2-before.txt`); after-fix `validate.sh` exit=0. No Mac/kitty/zmx visual validation.
Empty temporary HOME/env, Cargo offline; no network/harness/model/session/state calls in this repair.
Registry survey evidence above was retained, not refreshed by this repair.
Risks: tui-markdown explicitly **experimental PoC**; merman pre-1.0/recent; onig C toolchain; fancy
excludes some grammars. M1 still needs theme/caps, footnote context, incremental performance budgets,
terminal-output policy (not terminal emulation), large-diff limits, cache lifecycle and asset notices.
**Review:** Sol xhigh final round CLEAN (3 reviews, 2 fix rounds); design/research only, no M1 work.
Parent metric/test/limitation lines synchronized; retain owner approval boundary and real-Mac check last.
